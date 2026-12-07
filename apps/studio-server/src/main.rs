mod comfy_routes;
mod mcp_routes;
mod midi_routes;
mod prompt_routes;
mod rig_routes;
mod storyboard_routes;
mod video_routes;

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Serialize;
use std::{collections::HashMap, net::SocketAddr, sync::Arc};
use tokio::sync::Semaphore;
use studio_api::{
    ApiError, ApiErrorCode, CapabilitiesResponse, CapabilityStatus, ErrorEnvelope, GalleryRecentResponse,
    HealthResponse, ImageEditMetadata, ImageEditRequest, ImageGenerateRequest, ImageInput, JobReceipt,
    ProfileListResponse,
    ProfileUpsertRequest, ProviderCredentialRequest, SuccessEnvelope, validate_gif_options,
};
use studio_core::{
    CoreError, StudioCore,
    gallery_service::{GalleryError, GalleryThumbnail},
    image_gen_config::ImageGenConfig,
};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Clone)]
struct AppState {
    core: Arc<StudioCore>,
    comfy: comfy_routes::ComfyRouteState,
    video: Option<video_routes::VideoRouteState>,
    midi: Arc<studio_core::midi_service::MidiService>,
    storyboard: Arc<studio_core::storyboard_service::StoryboardService>,
    rig: Arc<rig_routes::RigService>,
    activity: Arc<studio_core::agent_activity::AgentActivityLog>,
    thumbnail_slots: Arc<Semaphore>,
}

#[derive(Debug)]
struct HttpApiError {
    status: StatusCode,
    request_id: Uuid,
    error: ApiError,
}

impl HttpApiError {
    fn new(
        status: StatusCode,
        request_id: Uuid,
        code: ApiErrorCode,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            status,
            request_id,
            error: ApiError {
                code,
                message: message.into(),
                retryable,
            },
        }
    }
}

impl IntoResponse for HttpApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorEnvelope {
                request_id: self.request_id,
                error: self.error,
            }),
        )
            .into_response()
    }
}

fn request_id(headers: &HeaderMap) -> Uuid {
    request_id_or(headers, None)
}

fn request_id_or(headers: &HeaderMap, fallback: Option<Uuid>) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .or(fallback)
        .unwrap_or_else(Uuid::new_v4)
}

fn map_core_error(error: CoreError, id: Uuid) -> HttpApiError {
    match error {
        CoreError::InvalidProfile(message) => HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        ),
        CoreError::ProfileNotFound => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::ProfileNotFound,
            "Profile was not found",
            false,
        ),
        CoreError::MissingDataDirectory => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::ServiceUnavailable,
            "Studio data directory is unavailable",
            true,
        ),
        _ => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Core operation failed",
            false,
        ),
    }
}

fn map_gallery_error(error: GalleryError, id: Uuid) -> HttpApiError {
    match error {
        GalleryError::NotFound
        | GalleryError::Video(video_routes::VideoServiceError::AssetNotFound | video_routes::VideoServiceError::ExportJobNotFound) => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "Asset not found",
            false,
        ),
        GalleryError::ImageTooLarge => HttpApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            id,
            ApiErrorCode::InvalidRequest,
            "Image asset exceeds thumbnail limits",
            false,
        ),
        GalleryError::InvalidImage | GalleryError::Video(video_routes::VideoServiceError::InvalidMedia) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "Asset cannot be used to create a thumbnail",
            false,
        ),
        GalleryError::Video(video_routes::VideoServiceError::ToolUnavailable) => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "Local FFmpeg is unavailable; use GET /api/v1/jobs/{jobId}/assets/{assetId} for video playback; no thumbnail was fabricated",
            true,
        ),
        GalleryError::Video(video_routes::VideoServiceError::ToolTimeout) => HttpApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            id,
            ApiErrorCode::UpstreamError,
            "Video thumbnail extraction timed out; use GET /api/v1/jobs/{jobId}/assets/{assetId} for video playback; no thumbnail was fabricated",
            true,
        ),
        GalleryError::Video(video_routes::VideoServiceError::ToolFailed(_) | video_routes::VideoServiceError::EmptyOutput) => HttpApiError::new(
            StatusCode::BAD_GATEWAY,
            id,
            ApiErrorCode::UpstreamError,
            "Local FFmpeg could not extract a video thumbnail; use GET /api/v1/jobs/{jobId}/assets/{assetId} for video playback; no thumbnail was fabricated",
            true,
        ),
        GalleryError::Storage(_)
        | GalleryError::Receipt(_)
        | GalleryError::Io(_)
        | GalleryError::Lock
        | GalleryError::Video(_) => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Gallery operation failed",
            false,
        ),
    }
}

fn success<T: Serialize>(id: Uuid, data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope {
        request_id: id,
        status: "succeeded".into(),
        data,
    })
}

async fn authorize(State(state): State<AppState>, request: Request<Body>, next: Next) -> Response {
    authorize_with(request, next, &state.core, false).await
}

async fn authorize_admin(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    authorize_with(request, next, &state.core, true).await
}

/// `/api/v1/agent/*` 与 `/mcp` 的本机分级鉴权策略。
///
/// 诚实安全模型（本机回环 + 跨站阻断 + 可选写操作令牌，不夸大为“零信任”）：
/// 1. 全部方法（含只读 `GET`/`HEAD`）：
///    - 强制校验真实 `ConnectInfo<SocketAddr>` 对端为回环地址（缺失时 fail-closed 返回 403，绝不静默放行）；
///    - 拒绝带 `Origin` 头的浏览器请求（401）及 `Sec-Fetch-Site: cross-site`（403）；
///    - `Host` 头仅允许 `127.0.0.1` / `localhost` / `[::1]`（防 DNS rebinding，401）。
/// 2. 写/删/计费/外部插件执行方法（`POST`/`PUT`/`DELETE`/`PATCH`，含 `POST /mcp`）：
///    - 当配置了 `STUDIO_AGENT_TOKEN` 环境变量，或数据目录存在非空 `agent-token` 文件时，
///      必须通过 `Authorization: Bearer <token>` 或 `X-Studio-Agent-Token: <token>` 提供匹配令牌（恒定时间比较），否则返回 401；
///    - 未配置令牌时仅依赖强回环 + 防跨站浏览器边界（向后兼容本机无令牌客户端），并在响应头 `X-Studio-Agent-Auth` 中诚实宣告当前策略。
#[derive(Clone, Debug)]
struct AgentAuthPolicy {
    write_token: Option<Arc<String>>,
    token_source: &'static str,
}

impl AgentAuthPolicy {
    fn loopback_only() -> Self {
        Self {
            write_token: None,
            token_source: "loopback-only",
        }
    }

    fn with_token(token: impl Into<String>, source: &'static str) -> Self {
        let trimmed = token.into().trim().to_owned();
        if trimmed.is_empty() {
            Self::loopback_only()
        } else {
            Self {
                write_token: Some(Arc::new(trimmed)),
                token_source: source,
            }
        }
    }

    fn from_token_file(data_dir: &std::path::Path) -> Option<Self> {
        let raw = std::fs::read_to_string(data_dir.join("agent-token")).ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self::with_token(trimmed.to_owned(), "file:agent-token"))
        }
    }

    fn resolve(data_dir: &std::path::Path) -> Self {
        if let Ok(env_token) = std::env::var("STUDIO_AGENT_TOKEN") {
            let trimmed = env_token.trim();
            if !trimmed.is_empty() {
                return Self::with_token(trimmed.to_owned(), "env:STUDIO_AGENT_TOKEN");
            }
        }
        if let Some(file_policy) = Self::from_token_file(data_dir) {
            return file_policy;
        }
        Self::loopback_only()
    }

    fn verify_write_token(&self, headers: &HeaderMap) -> bool {
        let Some(expected) = self.write_token.as_deref() else {
            return true;
        };
        let expected_bytes = expected.as_bytes();
        let bearer_ok = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .is_some_and(|cand| studio_core::constant_time_eq(expected_bytes, cand.as_bytes()));
        let header_ok = headers
            .get("x-studio-agent-token")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|cand| studio_core::constant_time_eq(expected_bytes, cand.as_bytes()));
        bearer_ok || header_ok
    }

    fn summary(&self) -> String {
        if self.write_token.is_some() {
            format!("loopback-read-open; write=token-required({})", self.token_source)
        } else {
            "loopback-read-open; write=loopback-only".to_owned()
        }
    }

    fn header_value(&self) -> HeaderValue {
        HeaderValue::from_str(&self.summary())
            .unwrap_or_else(|_| HeaderValue::from_static("loopback-read-open; write=loopback-only"))
    }
}

fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    match ip {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        std::net::IpAddr::V4(_) => false,
    }
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host_only = if trimmed.starts_with('[') {
        if let Some(end) = trimmed.find(']') {
            let rest = &trimmed[end + 1..];
            if rest.is_empty()
                || (rest.starts_with(':')
                    && !rest[1..].is_empty()
                    && rest[1..].bytes().all(|b| b.is_ascii_digit()))
            {
                &trimmed[..=end]
            } else {
                return false;
            }
        } else {
            return false;
        }
    } else {
        trimmed
            .rsplit_once(':')
            .map(|(name, _)| name)
            .unwrap_or(trimmed)
    };
    matches!(
        host_only.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    )
}

async fn authorize_agent(
    State(policy): State<AgentAuthPolicy>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let id = request_id(request.headers());
    // 1. 强回环校验（fail-closed）：缺少 ConnectInfo 或非回环对端一律 403 拒绝，绝不默认放行。
    let loopback = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| is_loopback_ip(peer.0.ip()));
    if !loopback {
        return HttpApiError::new(
            StatusCode::FORBIDDEN,
            id,
            ApiErrorCode::Unauthorized,
            "本机 Agent 通道仅接受真实回环连接（非回环或缺少 ConnectInfo 已拒绝）",
            false,
        )
        .into_response();
    }
    // 2. 拒绝浏览器跨站请求（Origin 头与 Sec-Fetch-Site: cross-site）。
    if request.headers().contains_key(header::ORIGIN) {
        return HttpApiError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "本机 Agent 通道不接受来自浏览器的请求（带 Origin 头）",
            false,
        )
        .into_response();
    }
    let is_cross_site = request
        .headers()
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("cross-site"));
    if is_cross_site {
        return HttpApiError::new(
            StatusCode::FORBIDDEN,
            id,
            ApiErrorCode::Unauthorized,
            "本机 Agent 通道拒绝跨站浏览器请求（Sec-Fetch-Site: cross-site）",
            false,
        )
        .into_response();
    }
    // 3. Host 校验：防 DNS rebinding —— 只认回环主机名（127.0.0.1 / localhost / [::1]）；
    //    非 UTF-8 畸形 Host 头按 fail-closed 拒绝，绝不回落为 true。
    let host_ok = match request.headers().get(header::HOST) {
        None => true, // 没有 Host 头（HTTP/1.0）且已通过真实回环 ConnectInfo 校验
        Some(value) => value.to_str().ok().is_some_and(is_loopback_host),
    };
    if !host_ok {
        return HttpApiError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "本机 Agent 通道只接受 127.0.0.1 / localhost / [::1]",
            false,
        )
        .into_response();
    }
    // 4. 读写分级鉴权：只读 GET/HEAD 保持回环直通；写/删/计费/插件执行（POST/PUT/DELETE/PATCH）
    //    在配置了 STUDIO_AGENT_TOKEN 或本机 agent-token 文件时强制校验恒定时间令牌。
    let is_read_only = matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    if !is_read_only && !policy.verify_write_token(request.headers()) {
        return HttpApiError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "本机 Agent 写/执行通道已启用令牌鉴权，请提供匹配的 Authorization: Bearer <token> 或 X-Studio-Agent-Token",
            false,
        )
        .into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-studio-agent-auth"),
        policy.header_value(),
    );
    response
}

async fn authorize_with(
    request: Request<Body>,
    next: Next,
    core: &StudioCore,
    admin_only: bool,
) -> Response {
    let id = request_id(request.headers());
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|token| {
            if admin_only {
                core.authorize_admin_bearer(token)
            } else {
                core.authorize_bearer(token)
            }
        })
        .unwrap_or(false);
    if !authorized {
        return HttpApiError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "Studio bearer token is missing or invalid",
            false,
        )
        .into_response();
    }
    next.run(request).await
}

async fn health(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<SuccessEnvelope<HealthResponse>> {
    success(request_id(&headers), state.core.health())
}

/// 工作台该显示成什么样：每家通道的比例/清晰度选项、默认值、能不能编辑/GIF。
///
/// 为什么单独一个端点而不是让前端自己推：
/// 选项与默认值必须与真正发请求时查的是**同一份表**。前端各推一份，
/// 就会出现「界面显示能选 2K、发出去报不支持」—— 这个坑我们踩过。
async fn studio_description(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<studio_api::StudioConfigResponse>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .describe_studio()
        .map(|value| success(id.clone(), value))
        .map_err(|error| map_core_error(error, id))
}

async fn capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<CapabilitiesResponse>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .capabilities()
        .map(|mut value| {
            value.comfyui = state.comfy.capability_status();
            value.video = state
                .video
                .as_ref()
                .map(video_routes::VideoRouteState::capability_status)
                .unwrap_or(CapabilityStatus {
                    configured: false,
                    available: None,
                    reason: Some("Video service is unavailable".into()),
                    observed_at: None,
                });
            success(id, value)
        })
        .map_err(|e| map_core_error(e, id))
}

/// dsh-image-gen 侧配置的保存回执：真正落库的那一份 + 规范化改了什么。
///
/// 为什么带 notes：静默改用户填的数是最坏的一种「智能」—— 用户看到 1000
/// 会以为是自己填的。改了就说改了。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageGenSettingsResponse {
    config: ImageGenConfig,
    notes: Vec<String>,
}

async fn image_gen_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<ImageGenConfig>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .try_image_gen_config()
        .map(|config| success(id, config))
        .map_err(|error| map_core_error(error, id))
}

async fn put_image_gen_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(config): Json<ImageGenConfig>,
) -> Result<Json<SuccessEnvelope<ImageGenSettingsResponse>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .save_image_gen_config(&config)
        .map(|(config, notes)| success(id, ImageGenSettingsResponse { config, notes }))
        .map_err(|error| map_core_error(error, id))
}

async fn profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<ProfileListResponse>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .profiles()
        .map(|profiles| success(id, ProfileListResponse { profiles }))
        .map_err(|e| map_core_error(e, id))
}

async fn upsert_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(profile_id): Path<String>,
    Json(input): Json<ProfileUpsertRequest>,
) -> Result<Json<SuccessEnvelope<studio_api::ProfileSummary>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .upsert_profile(&profile_id, input)
        .map(|profile| success(id, profile))
        .map_err(|e| map_core_error(e, id))
}

async fn put_profile_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(profile_id): Path<String>,
    Json(input): Json<ProviderCredentialRequest>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .store_provider_credential(&profile_id, &input.credential)
        .map_err(|error| map_core_error(error, id))?;
    Ok(success(
        id,
        serde_json::json!({"credentialConfigured": true}),
    ))
}

async fn delete_profile_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(profile_id): Path<String>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .core
        .clear_provider_credential(&profile_id)
        .map_err(|error| map_core_error(error, id))?;
    Ok(success(
        id,
        serde_json::json!({"credentialConfigured": false}),
    ))
}

async fn generate_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut input): Json<ImageGenerateRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    let id = request_id_or(&headers, input.request_id);
    input.request_id = Some(id);
    validate_gif_options(&input, false).map_err(|error| HttpApiError {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        request_id: id,
        error,
    })?;
    let (receipt, created) = state
        .core
        .enqueue_image_job(id, &input)
        .map_err(|error| map_core_error(error, id))?;
    schedule_image_job(&state, &receipt, created);
    let status = if created {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, success(id, receipt)))
}

async fn edit_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    const MAX_REFERENCE_BYTES: usize = 48 * 1024 * 1024;
    let header_id = request_id(&headers);
    let mut metadata: Option<ImageEditMetadata> = None;
    let mut images = Vec::new();
    let mut total_bytes = 0usize;
    while let Some(field) = multipart.next_field().await.map_err(|_| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            header_id,
            ApiErrorCode::InvalidRequest,
            "Malformed multipart edit request",
            false,
        )
    })? {
        let name = field.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "metadata" => {
                if metadata.is_some() {
                    return Err(HttpApiError::new(
                        StatusCode::BAD_REQUEST,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Edit metadata must appear once",
                        false,
                    ));
                }
                let bytes = field.bytes().await.map_err(|_| {
                    HttpApiError::new(
                        StatusCode::BAD_REQUEST,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Malformed edit metadata",
                        false,
                    )
                })?;
                if bytes.len() > 64 * 1024 {
                    return Err(HttpApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Edit metadata exceeds 64 KiB",
                        false,
                    ));
                }
                metadata = Some(serde_json::from_slice(&bytes).map_err(|_| {
                    HttpApiError::new(
                        StatusCode::BAD_REQUEST,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Edit metadata is not valid JSON",
                        false,
                    )
                })?);
            }
            "images" | "image" => {
                if images.len() >= 16 {
                    return Err(HttpApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Image edit accepts at most 16 input images",
                        false,
                    ));
                }
                let filename = field
                    .file_name()
                    .unwrap_or("reference-image.png")
                    .to_owned();
                let media_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_ascii_lowercase();
                if !matches!(
                    media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp"
                ) {
                    return Err(HttpApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Reference images must be PNG, JPEG, or WebP",
                        false,
                    ));
                }
                let bytes = field.bytes().await.map_err(|_| {
                    HttpApiError::new(
                        StatusCode::BAD_REQUEST,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Malformed reference image",
                        false,
                    )
                })?;
                // ★ 声明不可信，要读魔数。
                //
                //   上面那段只看了 Content-Type —— 而那是**客户端自己写的**。
                //   于是「声明 image/png、实际发 SVG」能过，实际发 JPEG 也能过，
                //   后者会把错的 media type 转给上游：Google 会按 PNG 解 JPEG，直接坏图。
                //
                //   `reference_image::resolve_bytes` 本来就写好并测过了，只是一直没人调。
                //   接上它之后，这里才真正兑现「只收 PNG/JPEG/WebP」这句话。
                let resolved = studio_core::reference_image::resolve_image(
                    studio_core::reference_image::ImageSource::Bytes {
                        bytes: &bytes,
                        declared_media_type: Some(&media_type),
                    },
                    &studio_core::reference_image::ResolveContext {
                        workspace_root: None,
                        max_total_bytes: Some(MAX_REFERENCE_BYTES),
                    },
                )
                .map_err(|error| {
                    HttpApiError::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        error.message,
                        false,
                    )
                })?;
                // 之后一路用**核实过的**类型，不再用声明的那个。
                let media_type = resolved.media_type.as_mime().to_owned();
                total_bytes = total_bytes.saturating_add(bytes.len());
                if bytes.len() > 16 * 1024 * 1024 || total_bytes > MAX_REFERENCE_BYTES {
                    return Err(HttpApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        header_id,
                        ApiErrorCode::InvalidRequest,
                        "Reference images exceed the configured byte limit",
                        false,
                    ));
                }
                images.push(ImageInput {
                    filename,
                    media_type,
                    bytes: bytes.to_vec(),
                });
            }
            _ => {
                return Err(HttpApiError::new(
                    StatusCode::BAD_REQUEST,
                    header_id,
                    ApiErrorCode::InvalidRequest,
                    "Unexpected multipart field",
                    false,
                ));
            }
        }
    }
    let mut metadata = metadata.ok_or_else(|| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            header_id,
            ApiErrorCode::InvalidRequest,
            "Edit metadata is required",
            false,
        )
    })?;
    let id = request_id_or(&headers, metadata.request_id);
    if metadata.output_format == Some(studio_api::OutputFormat::Gif) {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::UnsupportedCapability,
            "GIF output is generation-only",
            false,
        ));
    }
    metadata.request_id = Some(id);
    let request = ImageEditRequest { metadata, images };
    let (receipt, created) = state
        .core
        .enqueue_image_edit_job(id, &request)
        .map_err(|error| map_core_error(error, id))?;
    schedule_image_job(&state, &receipt, created);
    let status = if created {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, success(id, receipt)))
}

fn schedule_image_job(state: &AppState, receipt: &JobReceipt, created: bool) {
    if !created {
        return;
    }
    let core = state.core.clone();
    let job_id = receipt.job_id;
    tokio::spawn(async move {
        if let Err(error) = core.run_image_job(job_id).await {
            tracing::error!(job_id = %job_id, error = %error, "Image job execution failed before a terminal receipt was saved");
            // ★ 这里原来只写日志就完了：HTTP 早就回了 202「已提交」，
            //   而任务失败后 job 状态可能永远停在 queued —— 用户看到的是
            //   「一直转圈、不出图、也没有任何错误」。这正是「云端生图不可用」
            //   的直接原因。失败必须落到 job 上，查询才看得见。
            if let Err(save_error) = core.fail_image_job(job_id, &error) {
                tracing::error!(
                    job_id = %job_id,
                    error = %save_error,
                    "Image job failed AND the failure could not be recorded"
                );
            }
        }
    });
}

async fn job_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(job_id): Path<Uuid>,
) -> Result<Json<SuccessEnvelope<JobReceipt>>, HttpApiError> {
    let id = request_id(&headers);
    let image_job = state.core.get_job(job_id).map_err(|error| map_core_error(error, id))?;
    let receipt = match (image_job, state.video.as_ref()) {
        (None, Some(video)) => video_routes::video_job_receipt(&video.video, job_id)
            .map_err(|_| HttpApiError::new(StatusCode::INTERNAL_SERVER_ERROR, id, ApiErrorCode::InternalError, "Video job store unavailable", false))?,
        (receipt, _) => receipt,
    };
    receipt.map(|receipt| success(id, receipt))
        .ok_or_else(|| {
            HttpApiError::new(
                StatusCode::NOT_FOUND,
                id,
                ApiErrorCode::JobNotFound,
                "Job not found",
                false,
            )
        })
}

async fn asset_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((job_id, asset_id)): Path<(Uuid, Uuid)>,
) -> Result<Response, HttpApiError> {
    let request_id = request_id(&headers);
    let range_header = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    let asset = state
        .core
        .image_asset_path(job_id, asset_id)
        .map_err(|error| map_core_error(error, request_id))?;
    let Some((path, media_type)) = asset else {
        if let Some(video) = &state.video {
            return Ok(video_routes::video_asset_download_response(
                &video.video,
                job_id,
                asset_id,
                range_header,
                request_id,
            )
            .await);
        }
        return Err(HttpApiError::new(
            StatusCode::NOT_FOUND,
            request_id,
            ApiErrorCode::JobNotFound,
            "Asset not found",
            false,
        ));
    };
    Ok(video_routes::stream_file_response(path, media_type, range_header, request_id).await)
}

async fn gallery_recent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<SuccessEnvelope<GalleryRecentResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let limit = query
        .get("limit")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "limit must be a non-negative integer",
            false,
        ))?
        .unwrap_or(12)
        .min(32);
    let core = state.core.clone();
    let video = state.video.as_ref().map(|route| route.video.clone());
    let result = tokio::task::spawn_blocking(move || core.gallery_recent(limit, video.as_deref()))
        .await
        .map_err(|_| HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Gallery query failed",
            false,
        ))?;
    result
        .map(|value| success(id, value))
        .map_err(|error| map_gallery_error(error, id))
}

/// GET /api/v1/gallery/page —— 图库分页（游标 + 类型/关键词/收藏筛选）。
async fn gallery_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<SuccessEnvelope<studio_api::GalleryPageResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let request = studio_api::GalleryQuery {
        limit: query
            .get("limit")
            .map(|value| value.parse::<usize>())
            .transpose()
            .map_err(|_| HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "limit must be a non-negative integer",
                false,
            ))?,
        cursor: query.get("cursor").cloned(),
        media: query.get("media").cloned(),
        query: query.get("query").cloned(),
        favorite: query.get("favorite").cloned(),
        // 按模型/工作流精确筛选：丹房的工作流 id 会写进 model，
        // 所以 ?model=danfang 就等于「只看丹房出的图」。
        model: query.get("model").cloned(),
    };
    let core = state.core.clone();
    let video = state.video.as_ref().map(|route| route.video.clone());
    let result = tokio::task::spawn_blocking(move || core.gallery_page(&request, video.as_deref()))
        .await
        .map_err(|_| HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Gallery query failed",
            false,
        ))?;
    result
        .map(|value| success(id, value))
        .map_err(|error| map_gallery_error(error, id))
}

/// POST /api/v1/models/discover —— 用「还没保存」的地址和密钥拉一次模型列表。
///
/// 存在的理由很具体：用户填完服务地址和密钥后，**必须先知道这家支持哪些模型**，
/// 才能填「图片模型」「模型名称」。让人手打模型名，等于让他在猜。
///
/// 刻意不要求渠道已经保存：草稿状态也要能试 —— 试通了才值得存。
#[derive(Debug, serde::Deserialize)]
// ★ 必须 rename_all：前端发的是 camelCase（baseUrl / apiKey），
//   而 Rust 字段是 snake_case。少了这一行，serde 会把 baseUrl 当成未知字段安静丢掉，
//   于是服务端「没收到地址」—— 报错信息看着像用户没填，其实是他填了但被吃了。
#[serde(rename_all = "camelCase")]
struct DiscoverModelsRequest {
    /// 服务地址（openai 兼容中转站用）
    #[serde(default)]
    base_url: String,
    /// 服务商 slug（官方渠道用，比如 openai / dashscope）
    #[serde(default)]
    provider: Option<String>,
    /// 密钥。只在这一次请求里用到，不落盘。
    #[serde(default)]
    api_key: Option<String>,
}

async fn discover_models(
    State(_state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<DiscoverModelsRequest>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let base = body.base_url.trim().to_owned();
    let provider_slug = body.provider.as_deref().unwrap_or("").trim().to_owned();
    if base.is_empty() && provider_slug.is_empty() {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "填了服务地址或选一个服务商，才知道去哪儿拉模型",
            false,
        ));
    }
    // ★ 网络出站放在 studio-core 里做：server 没有 reqwest 依赖，
    //   而且「怎么问一家渠道要模型列表」本来就该和「怎么用它的模型」住在一起。
    let provider = if provider_slug.is_empty() {
        None
    } else {
        studio_api::Provider::from_slug(&provider_slug)
    };
    let key = body.api_key.as_deref().filter(|k| !k.trim().is_empty());
    let models = studio_core::channel_model_discovery::discover_for_draft(&base, provider, key).await;
    let ok = !models.is_empty();
    Ok(success(
        id,
        serde_json::json!({
            "models": models,
            "discovered": ok,
            // 拉不到时给一句能照着查的话，而不是一个空数组。
            "reason": if ok { serde_json::Value::Null } else { serde_json::json!("没拉取到模型：检查地址是否能访问 /v1/models、密钥是否有权限；有些中转站不提供这个接口，需要手填模型名") },
        }),
    ))
}

/// GET /api/v1/agent/comfyui/status —— 丹房只读状态。
///
/// 为什么需要包装而不是直接挂 `comfy_routes::status`：那一个挂在 `ComfyRouteState` 上，
/// 而 agent 组挂在 `AppState` 上。两者不兼容，硬转只会把类型问题推到运行期。
/// 这里从 `AppState.comfy` 取同一份配置快照，转成 JSON。
async fn agent_comfyui_status(
    State(state): State<AppState>,
) -> Json<SuccessEnvelope<serde_json::Value>> {
    let status = state.comfy.capability_status();
    // request_id 用固定的：这个 handler 没有 HeaderMap，而且这个端点是只读的，
    // 不需要按请求追踪（真要追踪走桌面端带 token 的那条）。
    let id = uuid::Uuid::nil();
    success(
        id,
        serde_json::json!({
            "configured": status.configured,
            "reason": status.reason,
        }),
    )
}

/// POST /api/v1/profile-test —— 探测渠道连通性。
///
/// 刻意做成 POST 而不是 GET：它**会带着密钥去打外部服务**，不该被浏览器预取或缓存命中。
///
/// 探测失败也回 200：「连不上」正是用户要知道的那个答案，不是 HTTP 错误。
#[derive(serde::Deserialize)]
struct TestChannelBody {
    #[serde(rename = "profileId")]
    profile_id: String,
}

async fn test_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<TestChannelBody>,
) -> Json<SuccessEnvelope<serde_json::Value>> {
    let id = request_id(&headers);
    // ★ 先同步取完材料，再 await 探测。顺序不能反：
    //   `&state.core` 一旦跨过 .await，future 就失去 Send，axum 会拒绝这个 handler，
    //   而它的报错是「Handler is not satisfied」—— 看不出真因。
    let material = state.core.channel_probe_material(&body.profile_id);
    let probe = match material {
        Ok((provider, base_url, api_key)) => {
            studio_core::probe_channel_once(provider, base_url, api_key).await
        }
        Err(error) => studio_core::ChannelProbe {
            reachable: false,
            status: None,
            detail: error.message,
        },
    };
    success(
        id,
        serde_json::json!({
            "reachable": probe.reachable,
            "status": probe.status,
            "detail": probe.detail,
        }),
    )
}

/// GET /api/v1/inspiration —— 内置灵感提示词库的目录。
///
/// 541 条、13 个分类，打包进二进制（见 `INSPIRATION_SNAPSHOT` 的注释）。
async fn inspiration_catalog(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let catalog = state
        .core
        .inspiration_catalog()
        .map_err(|error| map_core_error(error, id))?;
    // 走 public_inspiration_catalog 而不是直接序列化 catalog：
    // 那个函数的存在意义就是「这里不会带出 imagePath」。
    Ok(success(
        id,
        studio_core::inspiration::public_inspiration_catalog(&catalog),
    ))
}

/// GET /api/v1/inspiration/search —— 在灵感库里搜可复用的提示词。
///
/// 模型最需要的正是这条路：它手上常常只有「我想要某种感觉」，
/// 而这里能给它一条**已经被验证过有效**的完整提示词。
async fn inspiration_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<InspirationSearchQuery>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let request = studio_core::inspiration::InspirationSearchRequest {
        query: query.q.unwrap_or_default(),
        source_id: query.source,
        category: query.category,
        limit: query.limit,
    };
    let result = state
        .core
        .search_inspiration(&request)
        .map_err(|error| map_core_error(error, id))?;
    Ok(success(id, serde_json::to_value(result).unwrap_or(serde_json::Value::Null)))
}

/// 灵感搜索的查询参数。全部可选 —— 不给就返回全部（受 limit 约束）。
#[derive(Debug, Default, serde::Deserialize)]
struct InspirationSearchQuery {
    q: Option<String>,
    source: Option<String>,
    category: Option<String>,
    limit: Option<usize>,
}

/// POST /api/v1/jobs/{id}/assets/{asset_id}/save-workspace —— 把一件已有作品另存到工作区。
///
/// 和生成时的自动保存不是一回事：那个受 `saveToWorkspace` 开关约束，
/// 这个是用户点名要存 —— 点了就是要存，开关不该拦他。
async fn save_asset_workspace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((job_id, asset_id)): Path<(String, String)>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let (Ok(job_id), Ok(asset_id)) = (
        Uuid::parse_str(&job_id),
        Uuid::parse_str(&asset_id),
    ) else {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "job 或 asset 的 id 不是合法 UUID",
            false,
        ));
    };
    let saved = state
        .core
        .save_asset_to_workspace(job_id, asset_id)
        .map_err(|error| map_core_error(error, id))?;
    match saved {
        Some(path) => Ok(success(id, serde_json::json!({ "savedTo": path }))),
        None => Err(HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "这件作品不存在，或还没有成功生成",
            false,
        )),
    }
}

/// DELETE /api/v1/jobs/{job_id}/assets/{asset_id} —— 删除一张作品。
async fn delete_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    // 参数名必须与路由里的 {id} 一致 —— 换个名字看起来更清楚，但 axum 按名字绑定。
    Path((job_id, asset_id)): Path<(String, String)>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let (Ok(job_id), Ok(asset_id)) = (
        Uuid::parse_str(&job_id),
        Uuid::parse_str(&asset_id),
    ) else {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "job 或 asset 的 id 不是合法 UUID",
            false,
        ));
    };
    let removed = state
        .core
        .delete_asset(job_id, asset_id)
        .map_err(|error| map_gallery_error(error, id))?;
    Ok(success(id, serde_json::json!({ "removed": removed })))
}

/// POST /api/v1/canvas/{session}/state —— 客户端把画布状态推上来。
///
/// 校验在 Core 里（纯函数），这里只做「解 JSON → 交给 Core → 把带字段路径的错误原样回出去」。
/// ★ 错误信息必须透传：模型靠它知道是哪一屏的哪个节点坏了，糊成一句「格式无效」等于没说。
async fn canvas_push(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "画布推送不是合法 JSON",
            false,
        )
    })?;
    let push = studio_core::canvas_state::parse_push(&value, now_ms).map_err(|error| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            format!("画布推送被拒绝：{} —— {}", error.field, error.reason),
            false,
        )
    })?;
    let ack = state.core.apply_canvas_push(&session, &push).map_err(|reason| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            reason,
            false,
        )
    })?;
    state.core.save_canvas_raw_state(&session, value);
    Ok(success(
        id,
        serde_json::json!({
            "sessionId": ack.session_id,
            "nodeCount": ack.node_count,
            "selectionCount": ack.selection_count,
        }),
    ))
}

/// GET /api/v1/canvas/{session}/state —— 返回最近一次合法画布快照（供桌面端与 Agent 双向共创拉取）。
async fn canvas_get_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session): Path<String>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let raw = state
        .core
        .canvas_raw_state(&session)
        .unwrap_or(serde_json::Value::Null);
    Ok(success(id, raw))
}

/// POST /api/v1/agent/prompt/compile —— Agent 通道提示词编译端点（接受自然语言 text 或结构化 draft）。
async fn agent_prompt_compile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<SuccessEnvelope<studio_api::PromptOutputsResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let formats: Vec<String> = body
        .get("formats")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["moss".to_owned()]);
    let include_negative = body
        .get("includeNegative")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let draft = if let Some(d) = body.get("draft").filter(|v| v.is_object()) {
        d.clone()
    } else if let Some(text) = body.get("text").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = state
            .core
            .parse_prompt_text(studio_api::PromptTextRequest {
                text: text.to_owned(),
                show_nsfw: false,
            })
            .map_err(|err| {
                HttpApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    id,
                    ApiErrorCode::InvalidRequest,
                    err.to_string(),
                    false,
                )
            })?;
        serde_json::to_value(parsed).map_err(|err| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                err.to_string(),
                false,
            )
        })?
    } else {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "Provide either text or draft",
            false,
        ));
    };
    let compiled = state
        .core
        .compile_prompt_draft(draft, &formats, include_negative)
        .map_err(|err| {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                err.to_string(),
                false,
            )
        })?;
    Ok(success(id, compiled))
}

/// GET /api/v1/canvas/{session}/digest —— 给模型看的摘要（不含坐标）。
async fn canvas_digest(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session): Path<String>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let digest = state.core.canvas_digest(&session, now_ms);
    Ok(success(id, serde_json::json!({ "digest": digest })))
}

/// POST /api/v1/import/images —— 上传参考图，返回每张的实测类型与内容哈希。
///
/// 为什么不用 axum 的 `Multipart` 提取器：我们自己那份 `MultipartReader` 是**流式**的，
/// 超限时立刻返回错误而不是先把整个 body 收完。axum 的提取器会先缓冲，
/// 一次 40 MB 的上传会把内存顶上去，而我们要挡的正是这个。
///
/// 本端点**不落盘**：只做「解析 + 校验 + 算哈希」，把结果回给调用方。
/// 存到哪是调用方（或后续的 attachments 端点）的事 —— 这样这个端点可以纯粹被测试。
async fn import_images(
    State(_state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let Some(boundary) = studio_core::import_upload::parse_boundary(&content_type) else {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "请求必须是 multipart/form-data，且带 boundary",
            false,
        ));
    };
    let mut reader = studio_core::import_upload::MultipartReader::new(
        boundary,
        studio_core::import_upload::MultipartLimits::default(),
    )
    .map_err(|error| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            format!("multipart 边界不合法：{}", error.code()),
            false,
        )
    })?;
    let mut parts = Vec::new();
    let mut body = request.into_body().into_data_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| {
            HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "读取上传内容时中断",
                false,
            )
        })?;
        match reader.push(&chunk) {
            Ok(mut produced) => parts.append(&mut produced),
            Err(error) => {
                // 超限 / 格式坏：立刻停手，不再读剩下的 body。
                return Err(HttpApiError::new(
                    StatusCode::BAD_REQUEST,
                    id,
                    ApiErrorCode::InvalidRequest,
                    format!("上传内容被拒绝：{}", error.code()),
                    false,
                ));
            }
        }
    }
    let mut tail = reader.finish().map_err(|error| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            format!("上传内容不完整：{}", error.code()),
            false,
        )
    })?;
    parts.append(&mut tail);
    let report = studio_core::import_upload::import_parts(
        &parts,
        studio_core::import_upload::ImportLimits::default(),
    );
    let images: Vec<serde_json::Value> = report
        .images
        .iter()
        .map(|asset| {
            serde_json::json!({
                "name": asset.name,
                "mediaType": asset.media_type.as_mime(),
                "bytes": asset.bytes.len(),
                "contentHash": asset.content_hash,
            })
        })
        .collect();
    let failures: Vec<serde_json::Value> = report
        .failures
        .iter()
        .map(|failure| serde_json::json!({ "index": failure.index, "code": failure.code }))
        .collect();
    Ok(success(
        id,
        serde_json::json!({ "images": images, "failures": failures }),
    ))
}

/// POST /api/v1/gallery/batch/zip —— 把一批作品打成一个 ZIP 下载。
///
/// 与其它端点不同，它返回**二进制**而不是 JSON 信封 —— 因为是文件下载。
/// 出错时仍然回 JSON，这样客户端只用一个错误解析路径。
///
/// ★ 逐张失败不拖垮整包：选中的 20 张里 1 张文件没了，用户该拿到 19 张。
///   跳过的数量放在 `X-Skipped-Count` 头里，客户端可以据此提示。
async fn gallery_batch_zip(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<studio_api::GalleryBatchRequest>,
) -> Result<axum::response::Response, HttpApiError> {
    let id = request_id(&headers);
    // 打包比收藏重得多：每张都要读进内存再写进 zip。上限压得比收藏低。
    const MAX_ZIP: usize = 200;
    if input.asset_ids.len() > MAX_ZIP {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            format!("一次最多打包 {MAX_ZIP} 张，收到 {}", input.asset_ids.len()),
            false,
        ));
    }
    // asset_ids 是 "jobId:assetId" 的形状 —— 与缩略图端点保持同一套标识。
    let mut targets: Vec<(Uuid, Uuid)> = Vec::with_capacity(input.asset_ids.len());
    for raw in &input.asset_ids {
        let mut parts = raw.split(':');
        let (Some(job), Some(asset), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                format!("作品标识要写成 jobId:assetId，收到 {raw}"),
                false,
            ));
        };
        let (Ok(job), Ok(asset)) = (Uuid::parse_str(job), Uuid::parse_str(asset)) else {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                format!("作品标识里的 id 不是合法 UUID：{raw}"),
                false,
            ));
        };
        targets.push((job, asset));
    }
    let core = state.core.clone();
    // 打包是纯 CPU + 磁盘，放 blocking 池里，别占 async 线程。
    let bundle = tokio::task::spawn_blocking(move || core.bundle_assets_zip(&targets))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Zip task failed",
                true,
            )
        })?
        .map_err(|error| map_gallery_error(error, id))?;
    let skipped = bundle.skipped.len();
    let mut response = axum::response::Response::new(axum::body::Body::from(bundle.bytes));
    let headers_out = response.headers_mut();
    headers_out.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/zip"),
    );
    headers_out.insert(
        axum::http::header::CONTENT_DISPOSITION,
        axum::http::HeaderValue::from_static("attachment; filename=\"studio-gallery.zip\""),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&skipped.to_string()) {
        headers_out.insert("x-skipped-count", value);
    }
    Ok(response)
}

/// POST /api/v1/gallery/batch/favorite —— 批量设置收藏状态。
///
/// 与单个端点的语义差别是**故意的**：单个是 toggle（点一下翻面），
/// 批量是 set（把选中的都变成指定状态）。混用 toggle 会让「本来已收藏的」被取消，
/// 而用户点「收藏」时想的是「都收起来」。
async fn gallery_batch_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<studio_api::GalleryBatchRequest>,
) -> Result<Json<SuccessEnvelope<studio_api::GalleryBatchResponse>>, HttpApiError> {
    let id = request_id(&headers);
    // 一次点击不该能提交几万条：夹住批量规模，超了直接说清。
    const MAX_BATCH: usize = 500;
    if input.asset_ids.len() > MAX_BATCH {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            format!("一次最多 {MAX_BATCH} 条，收到 {}", input.asset_ids.len()),
            false,
        ));
    }
    let core = state.core.clone();
    let asset_ids = input.asset_ids.clone();
    let favorite = input.favorite;
    let result = tokio::task::spawn_blocking(move || core.set_favorites_batch(&asset_ids, favorite))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Batch favorite task failed",
                true,
            )
        })?
        .map_err(|error| map_gallery_error(error, id))?;
    let (applied, skipped) = result;
    Ok(success(
        id,
        studio_api::GalleryBatchResponse { applied, skipped },
    ).into())
}

/// POST /api/v1/gallery/assets/{assetId}/favorite —— 切换收藏，返回切换后的状态。
async fn gallery_toggle_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(asset_id): Path<String>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    if uuid::Uuid::parse_str(&asset_id).is_err() {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "assetId must be a UUID",
            false,
        ));
    }
    let core = state.core.clone();
    let target = asset_id.clone();
    let result = tokio::task::spawn_blocking(move || core.toggle_favorite(&target))
        .await
        .map_err(|_| HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Favorite toggle failed",
            false,
        ))?;
    result
        .map(|favorite| success(id, serde_json::json!({ "assetId": asset_id, "favorite": favorite })))
        .map_err(|error| map_gallery_error(error, id))
}

async fn asset_thumbnail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((job_text, asset_text)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, HttpApiError> {
    // 网格要 320 就够；中央预览要显示到 600–900 逻辑像素，得给更大的边长。
    let edge = query
        .get("edge")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(320);
    let id = request_id(&headers);
    let (Ok(job_id), Ok(asset_id)) = (Uuid::parse_str(&job_text), Uuid::parse_str(&asset_text)) else {
        return Err(HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "Asset not found",
            false,
        ));
    };
    let permit = state.thumbnail_slots.clone().try_acquire_owned().map_err(|_| {
        HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::ServiceUnavailable,
            "Thumbnail service is busy; retry shortly",
            true,
        )
    })?;
    let core = state.core.clone();
    let video = state.video.as_ref().map(|route| route.video.clone());
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if let Some(thumbnail) = core.image_thumbnail_sized(job_id, asset_id, edge)? {
            return Ok::<_, GalleryError>(Some(thumbnail));
        }
        match video {
            Some(video) => video
                .video_thumbnail_for_job(job_id, asset_id)
                .map_err(GalleryError::from),
            None => Ok(None),
        }
    })
    .await
    .map_err(|_| HttpApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        id,
        ApiErrorCode::InternalError,
        "Thumbnail worker failed",
        false,
    ))?;
    let thumbnail = result.map_err(|error| map_gallery_error(error, id))?.ok_or_else(|| {
        HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "Asset not found",
            false,
        )
    })?;
    Ok(thumbnail_response(thumbnail))
}

fn thumbnail_response(thumbnail: GalleryThumbnail) -> Response {
    let content_length = thumbnail.bytes.len().to_string();
    let mut response = Response::new(Body::from(thumbnail.bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(thumbnail.media_type),
    );
    if let Ok(value) = HeaderValue::from_str(&content_length) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct GalleryImportPngBody {
    #[serde(default)]
    title: String,
    png_base64: String,
}

fn decode_base64_standard(input: &str) -> Result<Vec<u8>, ()> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.len() % 4 != 0 {
        return Err(());
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0]).ok_or(())?;
        let b = val(chunk[1]).ok_or(())?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if chunk[3] != b'=' {
                return Err(());
            }
            break;
        }
        let c = val(chunk[2]).ok_or(())?;
        out.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' {
            break;
        }
        let d = val(chunk[3]).ok_or(())?;
        out.push((c << 6) | d);
    }
    Ok(out)
}

/// POST /api/v1/gallery/import-png & /api/v1/agent/gallery/import-png —— 将画板/重绘等生成的 PNG 字节收录入作品图库。
async fn gallery_import_png(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<GalleryImportPngBody>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let raw = body.png_base64.trim();
    if raw.is_empty() || raw.len() > 24 * 1024 * 1024 {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "PNG 载荷为空或超过 16 MiB 限制",
            false,
        ));
    }
    let bytes = decode_base64_standard(raw).map_err(|_| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "pngBase64 解码失败",
            false,
        )
    })?;
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "仅接受标准 PNG 图像字节流",
            false,
        ));
    }
    let title = {
        let t = body.title.trim();
        if t.is_empty() {
            "设计画板导出作品".to_owned()
        } else {
            t.chars().take(120).collect()
        }
    };
    let core = state.core.clone();
    let req_id = Uuid::new_v4();
    let receipt = tokio::task::spawn_blocking(move || {
        core.import_gallery_image(req_id, &title, "设计画板", &bytes)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "收录 PNG 到图库时工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_core_error(err, id))?;
    let first = receipt.artifacts.first();
    let asset_id = first.map(|a| a.asset_id.clone()).unwrap_or_default();
    let width = first.and_then(|a| a.width);
    let height = first.and_then(|a| a.height);
    Ok(success(
        id,
        serde_json::json!({
            "jobId": receipt.job_id.to_string(),
            "assetId": asset_id,
            "width": width,
            "height": height,
        }),
    ))
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityListQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default, alias = "since_seq")]
    since_seq: Option<u64>,
}

/// GET /api/v1/activity & GET /api/v1/agent/activity —— 返回 Agent 共创实况日志。
async fn list_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ActivityListQuery>,
) -> Json<SuccessEnvelope<serde_json::Value>> {
    let id = request_id(&headers);
    let limit = query.limit.unwrap_or(50);
    let entries = state.activity.list_recent(limit, query.since_seq);
    let latest_seq = state.activity.latest_seq();
    success(
        id,
        serde_json::json!({
            "latestSeq": latest_seq,
            "entries": entries,
        }),
    )
}

/// POST /api/v1/activity/clear & POST /api/v1/agent/activity/clear —— 清空实况缓存（保留单调序号水位）。
async fn clear_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<SuccessEnvelope<serde_json::Value>> {
    let id = request_id(&headers);
    state.activity.clear();
    let latest_seq = state.activity.latest_seq();
    success(
        id,
        serde_json::json!({
            "cleared": true,
            "latestSeq": latest_seq,
        }),
    )
}

async fn root() -> &'static str {
    "dsh-creative-studio Core API v1"
}

fn app_router(state: AppState) -> Router {
    app_router_with_agent_auth(state, AgentAuthPolicy::loopback_only())
}

fn app_router_with_agent_auth(state: AppState, agent_auth: AgentAuthPolicy) -> Router {
    let protected = Router::new()
        .route("/api/v1/capabilities", get(capabilities))
        .route("/api/v1/studio", get(studio_description))
        .route("/api/v1/image-gen/settings", get(image_gen_settings))
        .route("/api/v1/profiles", get(profiles))
        .route("/api/v1/images/generate", post(generate_image))
        .route("/api/v1/images/edit", post(edit_image))
        .route("/api/v1/gallery/recent", get(gallery_recent))
        .route("/api/v1/gallery/page", get(gallery_page))
        .route("/api/v1/gallery/assets/{asset_id}/favorite", post(gallery_toggle_favorite))
        .route("/api/v1/gallery/batch/favorite", post(gallery_batch_favorite))
        .route("/api/v1/gallery/batch/zip", post(gallery_batch_zip))
        .route("/api/v1/gallery/import-png", post(gallery_import_png))
        .route("/api/v1/import/images", post(import_images))
        .route("/api/v1/activity", get(list_activity))
        .route("/api/v1/activity/clear", post(clear_activity))
        .route(
            "/api/v1/canvas/{session}/state",
            get(canvas_get_state).post(canvas_push),
        )
        .route("/api/v1/canvas/{session}/digest", get(canvas_digest))
        .route("/api/v1/jobs/{id}", get(job_status))
        // ★ 同一条路径既 GET（下载）又 DELETE（删除）。
        //   踩过：另起一条 `/jobs/{job_id}/assets/{asset_id}` 会与这条冲突 ——
        //   参数名不同不算不同路由，axum 在**运行时**直接 panic，
        //   而 `cargo check` 和 `cargo build` 都是绿的。只有真启动才看得见。
        .route(
            "/api/v1/jobs/{id}/assets/{asset_id}",
            get(asset_download).delete(delete_asset),
        )
        .route("/api/v1/jobs/{job_id}/assets/{asset_id}/thumbnail", get(asset_thumbnail))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    let admin = Router::new()
        // 写配置比读配置危险一档：workspaceRoot 是一个文件系统路径，
        // 能改它就能把生成结果落到机器上任意目录。所以读走 protected、写走 admin。
        .route("/api/v1/image-gen/settings", put(put_image_gen_settings))
        .route("/api/v1/profiles/{id}", put(upsert_profile))
        .route("/api/v1/profile-test", post(test_channel))
        .route(
            "/api/v1/profiles/{id}/credential",
            put(put_profile_credential).delete(delete_profile_credential),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authorize_admin,
        ));
    // 本机 Agent 通道：路径与 protected 完全同构，只是免配对令牌。
    // 这样 DSH 插件只要把 base 换成 /api/v1/agent 就能用，不必持有桌面端的凭据。
    let agent = Router::new()
        .route("/api/v1/agent/capabilities", get(capabilities))
        // 丹房状态：agent 需要知道本地 ComfyUI 通不通，否则它没法判断
        // 「该让用户去启动 ComfyUI」还是「该等模型加载」。只读，不带任何改配置的能力。
        .route("/api/v1/agent/comfyui/status", get(agent_comfyui_status))
        // 工作台描述：DSH 侧要靠它知道每家通道能选什么、默认选哪个。
        // 不给 agent 这条路，插件就只能自己猜参数 —— 而猜错的表现是
        // 「界面上能选、发出去被拒」，最难查的那种。
        .route("/api/v1/agent/studio", get(studio_description))
        .route("/api/v1/agent/profiles", get(profiles))
        // 探测不写任何东西，只是带着已有密钥去读目录接口 —— 放进 agent 组是安全的。
        .route("/api/v1/agent/profile-test", post(test_channel))
        .route("/api/v1/agent/images/generate", post(generate_image))
        .route("/api/v1/agent/images/edit", post(edit_image))
        .route("/api/v1/agent/gallery/recent", get(gallery_recent))
        .route("/api/v1/agent/gallery/page", get(gallery_page))
        .route("/api/v1/agent/gallery/assets/{asset_id}/favorite", post(gallery_toggle_favorite))
        .route("/api/v1/agent/gallery/batch/favorite", post(gallery_batch_favorite))
        .route("/api/v1/agent/gallery/batch/zip", post(gallery_batch_zip))
        .route("/api/v1/agent/gallery/import-png", post(gallery_import_png))
        .route("/api/v1/agent/import/images", post(import_images))
        .route("/api/v1/agent/activity", get(list_activity))
        .route("/api/v1/agent/activity/clear", post(clear_activity))
        .route(
            "/api/v1/agent/canvas/{session}/state",
            get(canvas_get_state).post(canvas_push),
        )
        .route("/api/v1/agent/canvas/{session}/digest", get(canvas_digest))
        .route("/api/v1/agent/prompt/compile", post(agent_prompt_compile))
        .route("/api/v1/agent/jobs/{id}", get(job_status))
        .route("/api/v1/agent/jobs/{id}/assets/{asset_id}", get(asset_download))
        .route("/api/v1/agent/jobs/{job_id}/assets/{asset_id}/thumbnail", get(asset_thumbnail))
        // 灵感提示词库：模型手上常常只有「我想要某种感觉」，
        // 这里给它一条已经被验证过有效的完整提示词。
        .route("/api/v1/models/discover", post(discover_models))
        .route("/api/v1/agent/models/discover", post(discover_models))
        .route("/api/v1/agent/inspiration", get(inspiration_catalog))
        .route("/api/v1/agent/inspiration/search", get(inspiration_search))
        // 手动「另存到工作区」：agent 也该能用，否则它想帮用户存图就得绕一圈。
        .route(
            "/api/v1/agent/jobs/{id}/assets/{asset_id}/save-workspace",
            post(save_asset_workspace),
        )
        // ★ 刻意不含 /profiles/{id}/credential：那个接口能写服务商密钥，
        //   Agent 不需要，也不该有。这条边界比令牌本身更重要。
        // MCP 的 HTTP 腿：与上面同一组守卫、同一组能力，只是换成 JSON-RPC 说法。
        //   宿主不能 spawn 子进程（网页版 / 远程 / 沙箱）时填这个地址就能用。
        .route("/mcp", post(mcp_routes::mcp_post).get(mcp_routes::mcp_get))
        .route_layer(middleware::from_fn_with_state(
            agent_auth.clone(),
            authorize_agent,
        ));
    let video = state.video.clone();
    let midi_state = midi_routes::MidiRouteState {
        core: state.core.clone(),
        midi: state.midi.clone(),
        video: video.as_ref().map(|v| v.video.clone()),
    };
    let storyboard_state = storyboard_routes::StoryboardRouteState {
        core: state.core.clone(),
        storyboard: state.storyboard.clone(),
        video: video.as_ref().map(|v| v.video.clone()),
        midi: state.midi.clone(),
        activity: state.activity.clone(),
    };
    let rig_state = rig_routes::RigRouteState {
        core: state.core.clone(),
        rig: state.rig.clone(),
        video: video.as_ref().map(|v| v.video.clone()),
        activity: state.activity.clone(),
    };
    let router = Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .merge(protected)
        .merge(admin)
        .merge(agent)
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
        .with_state::<()>(state.clone())
        .merge(prompt_routes::router(state.core.clone()))
        .merge(comfy_routes::router_with_state(state.comfy.clone()))
        .merge(midi_routes::router_with_state(midi_state.clone()))
        .merge(
            midi_routes::agent_router_with_state(midi_state)
                .route_layer(middleware::from_fn_with_state(
                    agent_auth.clone(),
                    authorize_agent,
                )),
        )
        .merge(storyboard_routes::router_with_state(storyboard_state.clone()))
        .merge(
            storyboard_routes::agent_router_with_state(storyboard_state)
                .route_layer(middleware::from_fn_with_state(
                    agent_auth.clone(),
                    authorize_agent,
                )),
        )
        .merge(rig_routes::router_with_state(rig_state.clone()))
        .merge(
            rig_routes::agent_router_with_state(rig_state)
                .route_layer(middleware::from_fn_with_state(
                    agent_auth.clone(),
                    authorize_agent,
                )),
        );
    match video {
        Some(vstate) => router
            .merge(video_routes::router_with_state(vstate.clone()))
            .merge(
                video_routes::agent_router_with_state(vstate)
                    .route_layer(middleware::from_fn_with_state(
                        agent_auth,
                        authorize_agent,
                    )),
            ),
        None => router,
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("studio_server=info")),
        )
        .init();
    let core = Arc::new(StudioCore::open_default()?);
    let comfy = comfy_routes::state_from_core(core.clone());
    let video = match video_routes::state_from_core(core.clone()) {
        Ok(state) => Some(state),
        Err(error) => { tracing::warn!(%error, "Video service is unavailable"); None }
    };
    let midi = Arc::new(studio_core::midi_service::MidiService::open_at(
        core.data_dir().to_path_buf(),
    )?);
    let storyboard = Arc::new(studio_core::storyboard_service::StoryboardService::open_at(
        core.data_dir().to_path_buf(),
    )?);
    let rig = Arc::new(rig_routes::RigService::open_at(
        core.data_dir().to_path_buf(),
    )?);
    let activity = Arc::new(studio_core::agent_activity::AgentActivityLog::new());
    let state = AppState {
        core,
        comfy,
        video,
        midi,
        storyboard,
        rig,
        activity,
        thumbnail_slots: Arc::new(Semaphore::new(2)),
    };
    let agent_auth = AgentAuthPolicy::resolve(state.core.data_dir());
    let agent_auth_summary = agent_auth.summary();
    let app = app_router_with_agent_auth(state, agent_auth);
    let port = std::env::var("CREATIVE_STUDIO_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(47321);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(
        port = port,
        agent_auth = %agent_auth_summary,
        "Studio Core listening on loopback"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn start_mock_server() -> (SocketAddr, tokio::task::JoinHandle<()>, Arc<StudioCore>) {
        let dir = std::env::temp_dir().join(format!("studio-server-router-{}", Uuid::new_v4()));
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let app = app_router(AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: None,
            midi: Arc::new(
                studio_core::midi_service::MidiService::open_at(core.data_dir().to_path_buf())
                    .unwrap(),
            ),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(
                    core.data_dir().to_path_buf(),
                )
                .unwrap(),
            ),
            rig: Arc::new(
                rig_routes::RigService::open_at(core.data_dir().to_path_buf()).unwrap(),
            ),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (address, task, core)
    }

    #[tokio::test]
    async fn capabilities_reflect_shared_local_state_without_probing_comfyui() {
        let dir = std::env::temp_dir().join(format!("studio-server-capabilities-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("comfyui.json"),
            r#"{"baseUrl":"http://127.0.0.1:9","timeoutMs":1000,"launch":null,"selectedWorkflow":null,"workflows":{}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("video.json"), r#"{"allowExport":true}"#).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: Some(video_routes::state_from_core(core.clone()).unwrap()),
            midi: Arc::new(
                studio_core::midi_service::MidiService::open_at(core.data_dir().to_path_buf())
                    .unwrap(),
            ),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(
                    core.data_dir().to_path_buf(),
                )
                .unwrap(),
            ),
            rig: Arc::new(
                rig_routes::RigService::open_at(core.data_dir().to_path_buf()).unwrap(),
            ),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };

        let response = capabilities(State(state), HeaderMap::new()).await.unwrap();
        assert!(response.0.data.comfyui.configured);
        assert_eq!(response.0.data.comfyui.available, None);
        assert_eq!(response.0.data.video.available, Some(true));
        assert!(response.0.data.video.reason.as_deref().unwrap().contains("export is enabled"));

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn request(
        address: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let auth = token
            .map(|value| format!("Authorization: Bearer {value}\r\n"))
            .unwrap_or_default();
        let bytes = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(bytes.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8(response).unwrap();
        let status = text
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, text)
    }

    fn json_body(response: &str) -> serde_json::Value {
        let body = response.split("\r\n\r\n").nth(1).unwrap_or_default();
        // 可能是 chunked：取第一个 '{' 或 '[' 到最后一个 '}' 或 ']'
        let start = body.find(['{', '[']).unwrap_or(0);
        let end = body.rfind(['}', ']']).map(|i| i + 1).unwrap_or(body.len());
        serde_json::from_str(&body[start..end]).unwrap()
    }

    #[tokio::test]
    async fn mcp_http_leg_lists_shared_tools_and_answers_without_a_token() {
        let (address, server, _core) = start_mock_server().await;
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
        let (status, response) = request(address, "POST", "/mcp", None, init).await;
        assert_eq!(status, 200);
        let reply = json_body(&response);
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(reply["result"]["serverInfo"]["name"], "creative-studio");

        let (status, _) = request(address, "POST", "/mcp", None, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;
        assert_eq!(status, 202);

        let (_, response) = request(address, "POST", "/mcp", None, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).await;
        let tools = json_body(&response)["result"]["tools"].as_array().unwrap().len();
        assert_eq!(tools, 16);

        let call = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"studio_status","arguments":{}}}"#;
        let (_, response) = request(address, "POST", "/mcp", None, call).await;
        let result = &json_body(&response)["result"];
        assert_eq!(result["isError"], false);
        let payload: serde_json::Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["data"]["health"]["ready"], true);

        let (_, response) = request(address, "POST", "/mcp", None, r#"{"jsonrpc":"2.0","id":4,"method":"nope"}"#).await;
        assert_eq!(json_body(&response)["error"]["code"], -32601);
        server.abort();
    }

    #[tokio::test]
    async fn mcp_http_leg_refuses_local_paths_and_explains_empty_profiles() {
        let (address, server, _core) = start_mock_server().await;
        let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"studio_edit_image","arguments":{"profileId":"p","prompt":"x","paths":["C:/Windows/win.ini"]}}}"#;
        let (_, response) = request(address, "POST", "/mcp", None, call).await;
        let result = &json_body(&response)["result"];
        assert_eq!(result["isError"], true);
        assert!(result["content"][0]["text"].as_str().unwrap().contains("不读本机路径"));

        let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"studio_describe","arguments":{}}}"#;
        let (_, response) = request(address, "POST", "/mcp", None, call).await;
        let text = json_body(&response)["result"]["content"][0]["text"].as_str().unwrap().to_owned();
        assert!(text.contains("渠道设置"));
        server.abort();
    }

    #[tokio::test]
    async fn mcp_http_leg_rejects_browser_origins_like_the_agent_channel() {
        let (address, server, _core) = start_mock_server().await;
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 401"));
        server.abort();
    }

    #[tokio::test]
    async fn gallery_routes_require_bearer_and_reject_non_uuid_asset_ids_structurally() {
        let (address, server, _core) = start_mock_server().await;
        let (status, _) = request(address, "GET", "/api/v1/gallery/recent", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        let (status, response) = request(
            address,
            "GET",
            "/api/v1/gallery/recent?limit=12",
            Some("mock-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let envelope: serde_json::Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(envelope["status"], "succeeded");
        assert_eq!(envelope["data"]["items"].as_array().unwrap().len(), 0);

        let (status, response) = request(
            address,
            "GET",
            "/api/v1/jobs/not-a-uuid/assets/not-a-uuid/thumbnail",
            Some("mock-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND.as_u16());
        let envelope: serde_json::Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(envelope["error"]["code"], "job_not_found");
        assert!(!response.contains("assets"));
        server.abort();
    }

    fn profile_json() -> String {
        serde_json::json!({
            "label": "Mock profile",
            "provider": "openai-compat",
            "baseUrl": "http://127.0.0.1:9/v1",
            "model": "mock-image",
            "textModel": null,
            "models": {
                "mock-image": {
                    "sizes": ["1536x1024"],
                    "sizeTable": {"3:2": {"standard": "1536x1024"}},
                    "supportsCustomSize": true,
                    "qualities": [],
                    "outputFormats": ["png"],
                    "gifSupport": false,
                    "editSupport": false,
                    "extraBody": null
                }
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn router_enforces_admin_scope_and_never_returns_credentials() {
        let (address, server, core) = start_mock_server().await;
        let profile_path = "/api/v1/profiles/mock-profile";
        let input = profile_json();
        let (status, _) =
            request(address, "PUT", profile_path, Some("mock-api-token"), &input).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, _) = request(
            address,
            "PUT",
            profile_path,
            Some("mock-admin-token"),
            &input,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());

        let credential_path = "/api/v1/profiles/mock-profile/credential";
        let secret = "router-test-secret-never-return";
        let credential_body = serde_json::json!({"credential": secret}).to_string();
        let (status, _) = request(
            address,
            "PUT",
            credential_path,
            Some("mock-api-token"),
            &credential_body,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, response) = request(
            address,
            "PUT",
            credential_path,
            Some("mock-admin-token"),
            &credential_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(!response.contains(secret));
        assert!(response.contains("credentialConfigured"));
        assert!(core.resolve_provider_credential("mock-profile").unwrap() == secret);

        let (status, response) = request(
            address,
            "DELETE",
            credential_path,
            Some("mock-admin-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(!response.contains(secret));
        assert!(core.resolve_provider_credential("mock-profile").is_err());

        let (status, _) = request(
            address,
            "PUT",
            "/api/v1/profiles/missing-profile/credential",
            Some("mock-admin-token"),
            &credential_body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND.as_u16());
        server.abort();
    }

    /// image-gen 配置路由：读走配对令牌，写只认管理员令牌 ——
    /// 因为这份配置里有一个文件系统路径（workspaceRoot），能改它就能把文件落到任意目录。
    /// 同时验证规范化说明会如实带回（服务器不静默改用户填的数）。
    #[tokio::test]
    async fn image_gen_settings_route_reads_with_pairing_token_and_writes_only_with_admin() {
        let (address, server, core) = start_mock_server().await;
        let path = "/api/v1/image-gen/settings";

        let (status, _) = request(address, "GET", path, None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        let (status, response) = request(address, "GET", path, Some("mock-api-token"), "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        // 没存过时返回 DSH 的默认值
        for expected in [
            "\"saveToWorkspace\":true",
            "\"workspaceFolder\":\"dsh-image-gen\"",
            "\"imageTimeoutMs\":150000",
            "\"subscriptionTimeoutMs\":300000",
            "\"comfyuiTimeoutMs\":300000",
            "\"seedreamWatermark\":true",
        ] {
            assert!(response.contains(expected), "缺少 {expected}");
        }
        // 没有密钥字段
        for forbidden in ["apiKey", "secret", "credential"] {
            assert!(!response.contains(forbidden), "配置响应里出现了 {forbidden}");
        }

        let body = serde_json::json!({ "imageTimeoutMs": 200_000 }).to_string();
        let (status, _) = request(address, "PUT", path, Some("mock-api-token"), &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        // 管理员可以写；旧配置里 500ms 这类小值原样保留，并在 notes 里说明
        let body = serde_json::json!({
            "comfyuiTimeoutMs": 500,
            "saveToWorkspace": false,
        })
        .to_string();
        let (status, response) = request(address, "PUT", path, Some("mock-admin-token"), &body).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(response.contains("\"comfyuiTimeoutMs\":500"));
        assert!(response.contains("向后兼容"));
        assert!(response.contains("\"notes\""));
        assert_eq!(core.image_gen_config().comfyui_timeout_ms, 500);
        assert!(!core.image_gen_config().save_to_workspace);

        // 非法值直接拒，且不落库（不能出现「报错了但已经写进去」）
        let bad = serde_json::json!({ "workspaceFolder": "../escape" }).to_string();
        let (status, _) = request(address, "PUT", path, Some("mock-admin-token"), &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST.as_u16());
        assert_eq!(core.image_gen_config().workspace_folder, "dsh-image-gen");
        server.abort();
    }


    #[tokio::test]
    async fn router_accepts_either_bearer_and_preserves_accepted_job_receipt() {
        let (address, server, core) = start_mock_server().await;
        core.upsert_profile(
            "mock-profile",
            ProfileUpsertRequest {
                label: "Mock profile".into(),
                provider: "openai-compat".into(),
                base_url: "http://127.0.0.1:9/v1".into(),
                model: "mock-image".into(),
                text_model: None,
                models: serde_json::from_str(
                    &serde_json::json!({
                        "mock-image": {
                            "sizes": ["1536x1024"],
                            "sizeTable": {"3:2": {"standard": "1536x1024"}},
                            "supportsCustomSize": true, "qualities": [], "outputFormats": ["png"],
                            "gifSupport": false, "editSupport": false, "extraBody": null
                        }
                    })
                    .to_string(),
                )
                .unwrap(),
            },
        )
        .unwrap();
        let id = Uuid::new_v4();
        let body = serde_json::json!({
            "profileId": "mock-profile", "model": "mock-image", "prompt": "",
            "size": "1536x1024", "requestId": id
        })
        .to_string();
        let (status, response) = request(
            address,
            "POST",
            "/api/v1/images/generate",
            Some("mock-api-token"),
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED.as_u16());
        let first: serde_json::Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let job_id = first["data"]["jobId"].as_str().unwrap();
        assert_eq!(first["data"]["state"], "queued");

        let (status, response) = request(
            address,
            "POST",
            "/api/v1/images/generate",
            Some("mock-admin-token"),
            &body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let second: serde_json::Value =
            serde_json::from_str(response.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(second["data"]["jobId"], job_id);
        assert!(second["data"]["state"].is_string());
        server.abort();
    }

    async fn start_mock_server_with_video(
        allow_export: bool,
    ) -> (
        SocketAddr,
        tokio::task::JoinHandle<()>,
        Arc<StudioCore>,
        std::path::PathBuf,
    ) {
        let dir = std::env::temp_dir().join(format!("studio-server-video-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("video.json"),
            format!(r#"{{"allowExport":{allow_export}}}"#),
        )
        .unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let video = video_routes::state_from_core(core.clone()).unwrap();
        let app = app_router(AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: Some(video),
            midi: Arc::new(
                studio_core::midi_service::MidiService::open_at(core.data_dir().to_path_buf())
                    .unwrap(),
            ),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(
                    core.data_dir().to_path_buf(),
                )
                .unwrap(),
            ),
            rig: Arc::new(
                rig_routes::RigService::open_at(core.data_dir().to_path_buf()).unwrap(),
            ),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        (address, task, core, dir)
    }

    async fn read_body_bytes(response: Response) -> Vec<u8> {
        use futures_util::StreamExt;
        let mut out = Vec::new();
        let mut stream = response.into_body().into_data_stream();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn range_parser_and_stream_file_response_handle_200_206_416() {
        assert_eq!(video_routes::parse_http_byte_range("bytes=0-3", 10), Ok((0, 3)));
        assert_eq!(video_routes::parse_http_byte_range("bytes=4-", 10), Ok((4, 9)));
        assert_eq!(video_routes::parse_http_byte_range("bytes=-3", 10), Ok((7, 9)));
        assert_eq!(video_routes::parse_http_byte_range("bytes=-99", 10), Ok((0, 9)));
        assert_eq!(video_routes::parse_http_byte_range("bytes=0-999", 10), Ok((0, 9)));
        assert_eq!(video_routes::parse_http_byte_range("BYTES=2-5", 10), Ok((2, 5)));
        assert!(video_routes::parse_http_byte_range("bytes=0-1,2-3", 10).is_err());
        assert!(video_routes::parse_http_byte_range("bytes=0-0", 0).is_err());
        assert!(video_routes::parse_http_byte_range("bytes=10-12", 10).is_err());
        assert!(video_routes::parse_http_byte_range("bytes=5-2", 10).is_err());
        assert!(video_routes::parse_http_byte_range("bytes=-0", 10).is_err());
        assert!(video_routes::parse_http_byte_range("items=0-3", 10).is_err());
        assert!(video_routes::parse_http_byte_range("bytes=+0-3", 10).is_err());

        let dir = std::env::temp_dir().join(format!("studio-server-range-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.mp4");
        std::fs::write(&path, b"0123456789abcdef").unwrap();

        let full = video_routes::stream_file_response(
            path.clone(),
            "video/mp4".into(),
            None,
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
        assert_eq!(full.headers().get(header::CONTENT_LENGTH).unwrap(), "16");
        assert!(full.headers().get(header::CONTENT_RANGE).is_none());
        assert_eq!(read_body_bytes(full).await, b"0123456789abcdef");

        let partial = video_routes::stream_file_response(
            path.clone(),
            "video/mp4".into(),
            Some("bytes=2-5"),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
        assert_eq!(
            partial.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 2-5/16"
        );
        assert_eq!(partial.headers().get(header::CONTENT_LENGTH).unwrap(), "4");
        assert_eq!(read_body_bytes(partial).await, b"2345");

        let suffix = video_routes::stream_file_response(
            path.clone(),
            "video/mp4".into(),
            Some("bytes=-4"),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            suffix.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 12-15/16"
        );
        assert_eq!(read_body_bytes(suffix).await, b"cdef");

        let invalid = video_routes::stream_file_response(
            path.clone(),
            "video/mp4".into(),
            Some("bytes=100-200"),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(invalid.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            invalid.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */16"
        );
        assert!(read_body_bytes(invalid).await.is_empty());

        let multi = video_routes::stream_file_response(
            path.clone(),
            "video/mp4".into(),
            Some("bytes=0-1,2-3"),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(multi.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            multi.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */16"
        );

        let empty_path = dir.join("empty.mp4");
        std::fs::write(&empty_path, b"").unwrap();
        let empty_range = video_routes::stream_file_response(
            empty_path,
            "video/mp4".into(),
            Some("bytes=0-0"),
            Uuid::new_v4(),
        )
        .await;
        assert_eq!(empty_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(
            empty_range.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes */0"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn video_hardware_presets_strip_and_canvas_validation_routes() {
        let (address, server, core, dir) = start_mock_server_with_video(true).await;

        let (status, _) = request(address, "GET", "/api/v1/video/hardware", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        let (status, response) =
            request(address, "GET", "/api/v1/agent/video/hardware", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let hw = json_body(&response);
        assert_eq!(hw["status"], "succeeded");
        assert!(!hw["data"]["activeEncoder"].as_str().unwrap_or("").is_empty());
        assert!(!hw["data"]["displayName"].as_str().unwrap_or("").is_empty());
        assert!(hw["data"]["availableEncoders"].is_array());

        let (status, response) =
            request(address, "GET", "/api/v1/agent/video/presets", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let presets = json_body(&response);
        assert_eq!(presets["data"]["presets"].as_array().unwrap().len(), 5);
        assert_eq!(presets["data"]["presets"][0]["id"], "moonlight-cinema");

        // 非法画幅 / 帧率在建工程前即拒绝，绝不留下脏空工程
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/agent/video/projects",
            None,
            r#"{"name":"bad-odd-width","width":721,"height":720,"fps":30}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        let (status, _) = request(
            address,
            "POST",
            "/api/v1/agent/video/projects",
            None,
            r#"{"name":"bad-fps","width":1280,"height":720,"fps":120}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        let (status, response) =
            request(address, "GET", "/api/v1/agent/video/projects", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(json_body(&response)["data"].as_array().unwrap().len(), 0);

        let (status, response) = request(
            address,
            "POST",
            "/api/v1/agent/video/projects",
            None,
            r#"{"name":"valid-proj","width":1080,"height":1920,"fps":60}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16());
        let created = json_body(&response);
        let pid = created["data"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["data"]["canvas"]["width"], 1080);
        assert_eq!(created["data"]["canvas"]["height"], 1920);
        assert_eq!(created["data"]["canvas"]["fps"], 60);

        let (status, response) = request(
            address,
            "GET",
            &format!("/api/v1/agent/video/projects/{pid}/preview/strip?fps=12&edge=480&maxFrames=180"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let strip = json_body(&response);
        assert_eq!(strip["data"]["projectId"], pid);
        assert_eq!(strip["data"]["fps"], 12);
        assert_eq!(strip["data"]["edge"], 480);
        assert_eq!(strip["data"]["frames"].as_array().unwrap().len(), 0);

        // MCP HTTP 腿：batch > 32 拒绝、canvas session 校验、空工程导出透传 invalid_request
        let big_batch = serde_json::Value::Array(
            (0..33)
                .map(|i| serde_json::json!({"jsonrpc":"2.0","id":i,"method":"ping"}))
                .collect(),
        )
        .to_string();
        let (status, response) = request(address, "POST", "/mcp", None, &big_batch).await;
        assert_eq!(status, StatusCode::BAD_REQUEST.as_u16());
        assert_eq!(json_body(&response)["error"]["code"], -32600);

        let bad_session_call = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"studio_canvas_design","arguments":{"action":"digest","session":"../escape"}}}"#;
        let (_, response) = request(address, "POST", "/mcp", None, bad_session_call).await;
        let bad_session_res = json_body(&response);
        assert_eq!(bad_session_res["result"]["isError"], true);
        let bad_session_payload: serde_json::Value =
            serde_json::from_str(bad_session_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(bad_session_payload["error"]["code"], "invalid_request");

        let export_empty_call = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "studio_video_project",
                "arguments": { "action": "export", "projectId": pid, "format": "mp4" }
            }
        })
        .to_string();
        let (_, response) = request(address, "POST", "/mcp", None, &export_empty_call).await;
        let export_res = json_body(&response);
        assert_eq!(export_res["result"]["isError"], true);
        let export_payload: serde_json::Value =
            serde_json::from_str(export_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(export_payload["error"]["code"], "invalid_request");

        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn request_raw(
        address: SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let auth = token
            .map(|value| format!("Authorization: Bearer {value}\r\n"))
            .unwrap_or_default();
        let bytes = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(bytes.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split_at = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(response.len());
        let header_str = String::from_utf8_lossy(&response[..split_at]).into_owned();
        let body_bytes = if split_at + 4 <= response.len() {
            response[split_at + 4..].to_vec()
        } else {
            Vec::new()
        };
        let status = header_str
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, header_str, body_bytes)
    }

    fn test_png_1x1() -> Vec<u8> {
        vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 96, 248,
            207, 240, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
            130,
        ]
    }

    fn test_pcm_wav_bytes(sample_rate: u32, channels: u16, duration_ms: u64) -> Vec<u8> {
        let bits_per_sample: u16 = 16;
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
        let block_align = channels * (bits_per_sample / 8);
        let data_bytes = ((byte_rate as u64 * duration_ms) / 1000) as usize;
        let aligned_data = data_bytes - (data_bytes % (block_align as usize));
        let riff_size = (36 + aligned_data) as u32;
        let mut out = Vec::with_capacity(44 + aligned_data);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(aligned_data as u32).to_le_bytes());
        out.resize(44 + aligned_data, 0u8);
        out
    }

    async fn spawn_local_mock_tts_server(
        wav_bytes: Vec<u8>,
        fail_secret: String,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let wav_reply = wav_bytes.clone();
                let secret_echo = fail_secret.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_text.lines().next().unwrap_or_default();
                    let mut parts = first_line.split_whitespace();
                    let _method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let (status, content_type, body) = if req_text.contains(&secret_echo) {
                        (
                            401u16,
                            "application/json",
                            format!(
                                r#"{{"error":"rejected credential {secret_echo} in upstream"}}"#
                            )
                            .into_bytes(),
                        )
                    } else if path.ends_with("/voices") {
                        (
                            200u16,
                            "application/json",
                            serde_json::to_vec(&serde_json::json!({
                                "voices": [
                                    { "voice_id": "voice-moon-1", "name": "Moonlight Narrator", "category": "cloned" },
                                    { "voice_id": "voice-dawn-2", "name": "Dawn Studio", "category": "premade" }
                                ]
                            }))
                            .unwrap(),
                        )
                    } else if path.contains("/text-to-speech/") {
                        (200u16, "audio/wav", wav_reply)
                    } else {
                        (404u16, "application/json", b"{\"error\":\"not found\"}".to_vec())
                    };
                    let head = format!(
                        "HTTP/1.1 {status} MOCK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn wave3_tts_voiceover_srt_pip_and_wav_routes_end_to_end() {
        let (address, server, core, dir) = start_mock_server_with_video(true).await;
        let wav_bytes = test_pcm_wav_bytes(24_000, 1, 2200);
        let ok_key = format!("{}{}", "synthetic-tts-", "ok-99887766");
        let bad_key = format!("{}{}", "synthetic-tts-", "bad-55443322");
        let (tts_base, tts_mock) =
            spawn_local_mock_tts_server(wav_bytes.clone(), bad_key.clone()).await;

        // 1. Bearer 路由需鉴权；Agent 路由免 token 拉取音色列表
        let voices_body = serde_json::json!({
            "baseUrl": tts_base,
            "apiKey": ok_key,
        })
        .to_string();
        let (status, _) =
            request(address, "POST", "/api/v1/video/tts/voices", None, &voices_body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/video/tts/voices",
            None,
            &voices_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let voices_json = json_body(&resp);
        assert_eq!(voices_json["data"]["voices"].as_array().unwrap().len(), 2);
        assert_eq!(voices_json["data"]["voices"][0]["id"], "voice-moon-1");

        // 2. 上游报错严格脱敏，绝不泄露 apiKey
        let bad_voices_body = serde_json::json!({
            "baseUrl": tts_base,
            "apiKey": bad_key,
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/video/tts/voices",
            None,
            &bad_voices_body,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY.as_u16());
        assert!(!resp.contains(&bad_key), "response leaked apiKey: {resp}");
        assert!(resp.contains("[REDACTED]"));

        // 3. POST /api/v1/agent/video/tts/synthesize
        let synth_body = serde_json::json!({
            "provider": "eleven_labs_compat",
            "text": "第一句星河旁白。第二句画中画测试！",
            "baseUrl": tts_base,
            "apiKey": ok_key,
            "voiceName": "moonlight narrator",
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/video/tts/synthesize",
            None,
            &synth_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let synth_json = json_body(&resp);
        assert_eq!(synth_json["data"]["extension"], "wav");
        assert_eq!(synth_json["data"]["mimeType"], "audio/wav");
        assert_eq!(synth_json["data"]["durationMs"], 2200);
        assert_eq!(synth_json["data"]["resolvedVoiceId"], "voice-moon-1");
        assert!(!synth_json["data"]["audioBase64"].as_str().unwrap().is_empty());
        assert_eq!(
            synth_json["data"]["alignedOverlays"].as_array().unwrap().len(),
            2
        );

        // 4. 创建视频工程并执行 TTS 配音 + 字幕原子写入
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/video/projects",
            None,
            r#"{"name":"Wave3 配音测试工程"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16());
        let pid = json_body(&resp)["data"]["id"].as_str().unwrap().to_owned();

        let vo_body = serde_json::json!({
            "provider": "eleven_labs_compat",
            "text": "开场旁白第一句。接着第二句字幕！",
            "baseUrl": tts_base,
            "apiKey": ok_key,
            "voiceId": "voice-moon-1",
            "startMs": 500,
            "volume": 0.9,
            "attachSubtitles": true,
            "replaceSubtitles": false,
            "clipName": "主旁白轨"
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/tts-voiceover"),
            None,
            &vo_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        let vo_json = json_body(&resp);
        let media_id = vo_json["data"]["mediaId"].as_str().unwrap().to_owned();
        assert!(!vo_json["data"]["audioClipId"].as_str().unwrap().is_empty());
        assert_eq!(vo_json["data"]["subtitleCount"], 2);
        assert_eq!(vo_json["data"]["resolvedVoiceId"], "voice-moon-1");
        assert_eq!(
            vo_json["data"]["project"]["audioClips"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            vo_json["data"]["project"]["audioClips"][0]["startMs"],
            500
        );
        assert_eq!(
            vo_json["data"]["project"]["overlays"][0]["startMs"],
            500
        );

        // 5. GET /srt（纯文本 + ?format=json）
        let (status, headers, raw_srt) = request_raw(
            address,
            "GET",
            &format!("/api/v1/agent/video/projects/{pid}/srt"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(headers.to_ascii_lowercase().contains("text/plain; charset=utf-8"));
        let srt_str = String::from_utf8(raw_srt).unwrap();
        assert!(srt_str.contains("00:00:00,500 -->"), "unexpected srt: {srt_str}");
        assert!(srt_str.contains("开场旁白第一句"));

        let (status, resp) = request(
            address,
            "GET",
            &format!("/api/v1/agent/video/projects/{pid}/srt?format=json"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(json_body(&resp)["data"]["srt"].as_str().unwrap().contains("开场旁白第一句"));

        // 6. replaceSubtitles=true 替换旧字幕
        let replace_vo = serde_json::json!({
            "provider": "eleven_labs_compat",
            "text": "全新单句覆盖字幕。",
            "baseUrl": tts_base,
            "apiKey": ok_key,
            "voiceId": "voice-moon-1",
            "replaceSubtitles": true,
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/tts-voiceover"),
            None,
            &replace_vo,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let replaced = json_body(&resp);
        assert_eq!(replaced["data"]["subtitleCount"], 1);
        assert_eq!(
            replaced["data"]["project"]["overlays"].as_array().unwrap().len(),
            1
        );

        // 7. GET /api/v1/agent/video/media/{media_id}/wav 直接返回 audio/wav 流 + 防非法 ID
        let (status, headers, wav_out) = request_raw(
            address,
            "GET",
            &format!("/api/v1/agent/video/media/{media_id}/wav"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(headers.to_ascii_lowercase().contains("audio/wav"));
        assert!(wav_out.len() >= 44 && &wav_out[0..4] == b"RIFF" && &wav_out[8..12] == b"WAVE");

        let (status, _, _) = request_raw(
            address,
            "GET",
            "/api/v1/agent/video/media/not-a-valid-uuid/wav",
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        // 8. POST /api/v1/agent/video/projects/{id}/pip/from-gallery
        let (gallery_job, _) = core
            .import_comfy_image(Uuid::new_v4(), "pip-sticker", &test_png_1x1())
            .unwrap();
        let pip_default_body = serde_json::json!({
            "jobId": gallery_job.job_id.to_string(),
            "assetId": gallery_job.artifacts[0].asset_id,
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/pip/from-gallery"),
            None,
            &pip_default_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        let pip_proj = json_body(&resp);
        let pip0 = &pip_proj["data"]["pipClips"][0];
        assert_eq!(pip0["startMs"], 0);
        assert_eq!(pip0["durationMs"], 4000);
        assert!((pip0["xNorm"].as_f64().unwrap() - 0.68).abs() < 1e-4);
        assert!((pip0["yNorm"].as_f64().unwrap() - 0.08).abs() < 1e-4);
        assert!((pip0["scale"].as_f64().unwrap() - 0.28).abs() < 1e-4);
        assert!((pip0["opacity"].as_f64().unwrap() - 1.0).abs() < 1e-4);

        tts_mock.abort();
        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wave4_storyboard_routes_mcp_15_tools_and_activity_feed_end_to_end() {
        let (address, server, core, dir) = start_mock_server_with_video(true).await;

        // 1. Bearer 鉴权检查：/api/v1/storyboards 与 /api/v1/activity
        let (status, _) = request(address, "GET", "/api/v1/storyboards", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, _) = request(address, "GET", "/api/v1/activity", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, resp) = request(
            address,
            "GET",
            "/api/v1/activity",
            Some("mock-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(json_body(&resp)["data"]["latestSeq"], 0);

        // 种一张真实图库作品供分镜绑定与画中画测试
        let (gallery_job, _) = core
            .import_comfy_image(Uuid::new_v4(), "sb-shot-frame", &test_png_1x1())
            .unwrap();
        let job_id = gallery_job.job_id.to_string();
        let asset_id = gallery_job.artifacts[0].asset_id.clone();

        // 2. HTTP Agent 分镜路由 CRUD + bind + assemble + activity 自动记录
        let create_body = serde_json::json!({
            "title": "月光分镜实测",
            "script": "第一镜银月升起。第二镜微风拂窗。第三镜星辰落湖。",
            "stylePreset": "moonlight_cinema",
            "bgmTemplateId": "moonlight_nocturne",
            "targetShots": 3
        })
        .to_string();
        let (status, resp) =
            request(address, "POST", "/api/v1/agent/storyboards", None, &create_body).await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        let sb = json_body(&resp)["data"].clone();
        let sb_id = sb["id"].as_str().unwrap().to_owned();
        let shot0_id = sb["shots"][0]["id"].as_str().unwrap().to_owned();
        assert_eq!(sb["shots"].as_array().unwrap().len(), 3);

        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/storyboards/{sb_id}/shots/{shot0_id}/bind"),
            None,
            &serde_json::json!({ "jobId": job_id, "assetId": asset_id }).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(json_body(&resp)["data"]["shots"][0]["status"], "asset_ready");

        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/storyboards/{sb_id}/assemble"),
            None,
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        let assembled = json_body(&resp)["data"].clone();
        assert_eq!(assembled["assembledClips"], 3);
        assert_eq!(assembled["bgmAttached"], true);
        let assembled_vid = assembled["videoProjectId"].as_str().unwrap().to_owned();

        // 验证 assemble 已写入活动实况流
        let (status, resp) =
            request(address, "GET", "/api/v1/agent/activity?limit=10", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let act1 = json_body(&resp)["data"].clone();
        let seq_after_http = act1["latestSeq"].as_u64().unwrap();
        assert!(seq_after_http >= 1);
        assert_eq!(act1["entries"][0]["source"], "agent-api");
        assert_eq!(act1["entries"][0]["tool"], "studio_storyboard");
        assert_eq!(act1["entries"][0]["action"], "assemble");
        assert_eq!(act1["entries"][0]["targetId"], assembled_vid);

        // 3. MCP HTTP 腿调用第 15 个工具 studio_storyboard + studio_video_project(attach_pip/export_srt)
        let mcp_sb_create = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "studio_storyboard",
                "arguments": {
                    "action": "create",
                    "title": "MCP 分镜工程",
                    "script": "开场星河。主体流动。落幕余韵。",
                    "targetShots": 3
                }
            }
        })
        .to_string();
        let (status, resp) = request(address, "POST", "/mcp", None, &mcp_sb_create).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let mcp_sb_res = json_body(&resp)["result"].clone();
        assert_eq!(mcp_sb_res["isError"], false);
        let mcp_sb_payload: serde_json::Value =
            serde_json::from_str(mcp_sb_res["content"][0]["text"].as_str().unwrap()).unwrap();
        let mcp_sb_id = mcp_sb_payload["data"]["id"].as_str().unwrap().to_owned();

        let mcp_sb_assemble = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": {
                "name": "studio_storyboard",
                "arguments": { "action": "assemble", "projectId": mcp_sb_id }
            }
        })
        .to_string();
        let (_, resp) = request(address, "POST", "/mcp", None, &mcp_sb_assemble).await;
        let mcp_asm_res = json_body(&resp)["result"].clone();
        assert_eq!(mcp_asm_res["isError"], false);
        let mcp_asm_payload: serde_json::Value =
            serde_json::from_str(mcp_asm_res["content"][0]["text"].as_str().unwrap()).unwrap();
        let mcp_vid = mcp_asm_payload["data"]["videoProjectId"].as_str().unwrap().to_owned();

        // MCP studio_video_project: attach_pip + export_srt
        let mcp_pip = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 103,
            "method": "tools/call",
            "params": {
                "name": "studio_video_project",
                "arguments": {
                    "action": "attach_pip",
                    "projectId": mcp_vid,
                    "jobId": job_id,
                    "assetId": asset_id,
                    "label": "MCP 贴纸"
                }
            }
        })
        .to_string();
        let (_, resp) = request(address, "POST", "/mcp", None, &mcp_pip).await;
        let mcp_pip_res = json_body(&resp)["result"].clone();
        assert_eq!(mcp_pip_res["isError"], false);

        let mcp_srt = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 104,
            "method": "tools/call",
            "params": {
                "name": "studio_video_project",
                "arguments": { "action": "export_srt", "projectId": mcp_vid }
            }
        })
        .to_string();
        let (_, resp) = request(address, "POST", "/mcp", None, &mcp_srt).await;
        let mcp_srt_res = json_body(&resp)["result"].clone();
        assert_eq!(mcp_srt_res["isError"], false);
        let mcp_srt_payload: serde_json::Value =
            serde_json::from_str(mcp_srt_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(mcp_srt_payload["data"]["srt"].as_str().unwrap().contains("-->"));

        // 4. 增量查询 sinceSeq + clear 保留单调序号水位
        let (status, resp) = request(
            address,
            "GET",
            &format!("/api/v1/agent/activity?sinceSeq={seq_after_http}&limit=20"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let delta = json_body(&resp)["data"].clone();
        let entries = delta["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().all(|e| e["source"] == "mcp-http" && e["ok"] == true));
        let latest_before_clear = delta["latestSeq"].as_u64().unwrap();
        assert_eq!(latest_before_clear, seq_after_http + 4);

        let (status, resp) =
            request(address, "POST", "/api/v1/agent/activity/clear", None, "{}").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let cleared = json_body(&resp)["data"].clone();
        assert_eq!(cleared["cleared"], true);
        assert_eq!(cleared["latestSeq"], latest_before_clear);

        let (_, resp) = request(address, "GET", "/api/v1/agent/activity", None, "").await;
        let after_clear = json_body(&resp)["data"].clone();
        assert_eq!(after_clear["entries"].as_array().unwrap().len(), 0);
        assert_eq!(after_clear["latestSeq"], latest_before_clear);

        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn soulrig_http_routes_psd_roundtrip_hot_reload_plugin_and_mcp_end_to_end() {
        let (address, server, core, dir) = start_mock_server_with_video(true).await;

        // 1. Protected Bearer 路由鉴权保护
        let (status, _) = request(address, "GET", "/api/v1/rigs", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, resp) =
            request(address, "GET", "/api/v1/rigs", Some("mock-api-token"), "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(json_body(&resp)["data"]["projects"].as_array().unwrap().len(), 0);

        // 2. 创建演示角色（201 Created）
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/demo",
            None,
            r#"{"name":"端到端砚青角色","presetId":"yanqing-slow-hair-preset"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        let created = json_body(&resp)["data"]["project"].clone();
        let pid = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["name"], "端到端砚青角色");
        assert_eq!(created["presetId"], "yanqing-slow-hair-preset");
        assert_eq!(created["canvasWidth"], 512);
        assert_eq!(created["canvasHeight"], 640);
        let layer0_id = created["layers"][0]["id"].as_str().unwrap().to_owned();

        // 3. 导出 .soulrig 二进制流与落盘 JSON
        let (status, hdrs, soulrig_bin) = request_raw(
            address,
            "GET",
            &format!("/api/v1/agent/rigs/{pid}/export/soulrig"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(hdrs.to_ascii_lowercase().contains("application/octet-stream"));
        assert!(soulrig_bin.starts_with(b"SOULRIG1"));

        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/rigs/{pid}/export/soulrig"),
            None,
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let exp_rig = json_body(&resp)["data"].clone();
        assert_eq!(exp_rig["byteLen"].as_u64().unwrap() as usize, soulrig_bin.len());
        assert_eq!(exp_rig["crc32Hex"].as_str().unwrap().len(), 8);

        // 4. 导出分层 PSD 二进制流并执行 import-psd 往返（同时验证非 8BPS 被拒绝）
        let (status, hdrs, psd_bin) = request_raw(
            address,
            "GET",
            &format!("/api/v1/agent/rigs/{pid}/export/psd"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(hdrs.to_ascii_lowercase().contains("image/vnd.adobe.photoshop"));
        assert!(psd_bin.starts_with(b"8BPS"));

        let bad_psd_body = serde_json::json!({
            "name": "坏文件",
            "psdBase64": midi_routes::base64_encode(b"NOT_A_PSD_HEADER")
        })
        .to_string();
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/import-psd",
            None,
            &bad_psd_body,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        let reimport_body = serde_json::json!({
            "name": "往返再导入角色",
            "psdBase64": midi_routes::base64_encode(&psd_bin)
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/import-psd",
            None,
            &reimport_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        let reimported = json_body(&resp)["data"]["project"].clone();
        let reimported_id = reimported["id"].as_str().unwrap().to_owned();
        assert_ne!(reimported_id, pid);
        assert_eq!(reimported["stats"]["layerCount"], created["stats"]["layerCount"]);

        // 5. auto-rig 重跑 + overrides + 参数/物理校验（拒绝 Inf）
        let autorig_body = serde_json::json!({
            "overrides": {
                layer0_id.clone(): { "semantic": "hair_back", "visible": false }
            }
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/rigs/{pid}/auto-rig"),
            None,
            &autorig_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        assert_eq!(json_body(&resp)["data"]["project"]["layers"][0]["visible"], false);

        // 恢复图层可见性用于渲染
        let (status, _) = request(
            address,
            "PUT",
            &format!("/api/v1/agent/rigs/{pid}/layers/{layer0_id}"),
            None,
            r#"{"visible":true,"opacity":0.95}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());

        // 正常更新参数不得篡改出厂 default
        let (status, resp) = request(
            address,
            "PUT",
            &format!("/api/v1/agent/rigs/{pid}/parameters"),
            None,
            r#"{"values":{"ParamAngleX":15.0}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let param_angle_x = json_body(&resp)["data"]["project"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "ParamAngleX")
            .unwrap()
            .clone();
        assert_eq!(param_angle_x["value"], 15.0);
        assert_eq!(param_angle_x["default"], 0.0);

        // 拒绝极大溢出 Inf 参数
        let (status, _) = request(
            address,
            "PUT",
            &format!("/api/v1/agent/rigs/{pid}/parameters"),
            None,
            r#"{"values":{"ParamAngleX":1e40}}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        let (status, _) = request(
            address,
            "PUT",
            &format!("/api/v1/agent/rigs/{pid}/physics"),
            None,
            r#"{"damping":1e40}"#,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        // 6. render-frame 输出真实 PNG + export/gif 入图库 + push-to-video 挂入视频工程
        let (status, hdrs, frame_png) = request_raw(
            address,
            "POST",
            &format!("/api/v1/agent/rigs/{pid}/render-frame"),
            None,
            r#"{"width":160,"height":200,"transparent":true}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(hdrs.to_ascii_lowercase().contains("image/png"));
        assert!(frame_png.starts_with(b"\x89PNG\r\n\x1a\n"));

        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/rigs/{pid}/push-to-video"),
            None,
            r#"{"motion":"idle_breath","width":128,"height":160,"fps":8,"frames":6}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        let pushed = json_body(&resp)["data"].clone();
        assert_eq!(pushed["attached"], true);
        assert!(pushed["videoProjectId"].as_str().is_some());
        assert!(pushed["jobId"].as_str().is_some());
        assert!(pushed["assetId"].as_str().is_some());

        // 7. 零重启热加载新插件并在同一运行实例上直接执行插件导出
        let (status, resp) = request(address, "GET", "/api/v1/agent/rig-plugins", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let plugins_dir =
            std::path::PathBuf::from(json_body(&resp)["data"]["pluginsDir"].as_str().unwrap());
        let new_plugin_dir = plugins_dir.join("runtime-hot-exporter");
        std::fs::create_dir_all(&new_plugin_dir).unwrap();
        std::fs::write(
            new_plugin_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "runtime-hot-exporter",
                "name": "运行期热加载导出器",
                "version": "1.0.0",
                "kind": "exporter",
                "enabled": true,
                "description": "无需重启服务即可被加载并导出",
                "config": { "mode": "inochi_json" }
            }))
            .unwrap(),
        )
        .unwrap();

        let (status, resp) =
            request(address, "POST", "/api/v1/agent/rig-plugins/reload", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let reload_data = json_body(&resp)["data"].clone();
        assert!(reload_data["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "runtime-hot-exporter"));

        let (status, resp) = request(
            address,
            "POST",
            &format!("/api/v1/agent/rigs/{pid}/export/plugin/runtime-hot-exporter"),
            None,
            r#"{"fileName":"hot-puppet.json"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16(), "{resp}");
        let export_out = json_body(&resp)["data"]["outcome"].clone();
        assert_eq!(export_out["pluginId"], "runtime-hot-exporter");
        assert!(export_out["bytesWritten"].as_u64().unwrap() > 100);
        assert!(std::path::Path::new(export_out["outputPath"].as_str().unwrap()).is_file());

        // 8. 路径穿越与 Windows 保留设备名拦截 + MCP HTTP 通道与 Activity 账本验证
        for bad_export_name in ["../escape.json", "CON", "NUL.json", "COM1.json"] {
            let (status, _) = request(
                address,
                "POST",
                &format!("/api/v1/agent/rigs/{pid}/export/plugin/runtime-hot-exporter"),
                None,
                &serde_json::json!({ "fileName": bad_export_name }).to_string(),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY.as_u16(),
                "expected bad fileName {bad_export_name:?} to return 422"
            );
        }

        for bad_id in ["bad..id", "CON", "NUL", "AUX"] {
            let (status, _) = request(
                address,
                "GET",
                &format!("/api/v1/agent/rigs/{bad_id}"),
                None,
                "",
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY.as_u16(),
                "expected bad projectId {bad_id:?} to return 422"
            );
        }

        // 验证各变更/导出 HTTP 路由均已记入 activity 账本（与 MCP 粒度一致）
        let (status, act_resp) =
            request(address, "GET", "/api/v1/agent/activity?limit=30", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let act_entries = json_body(&act_resp)["data"]["entries"]
            .as_array()
            .unwrap()
            .clone();
        for expected_action in [
            "create_demo",
            "export_soulrig",
            "import_psd",
            "auto_rig",
            "update_layer",
            "update_params",
            "push_to_video",
            "reload_plugins",
            "run_exporter_plugin",
        ] {
            assert!(
                act_entries
                    .iter()
                    .any(|e| e["tool"] == "studio_rig_project" && e["action"] == expected_action),
                "activity 账本缺少 HTTP 动作 {expected_action}"
            );
        }

        let mcp_call = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "tools/call",
            "params": {
                "name": "studio_rig_project",
                "arguments": { "action": "list" }
            }
        })
        .to_string();
        let (status, resp) = request(address, "POST", "/mcp", None, &mcp_call).await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let mcp_res = json_body(&resp)["result"].clone();
        assert_eq!(mcp_res["isError"], false);
        let mcp_payload: serde_json::Value =
            serde_json::from_str(mcp_res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(mcp_payload["data"]["projects"].as_array().unwrap().len(), 2);

        // 9. 删除往返导入工程
        let (status, resp) = request(
            address,
            "DELETE",
            &format!("/api/v1/agent/rigs/{reimported_id}"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(json_body(&resp)["data"]["deleted"], true);

        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn soulrig_phase2_decompose_image_http_hybrid_fallback_and_cloud_mock_end_to_end() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (address, server, core, dir) = start_mock_server_with_video(true).await;

        // 构造真实透明底二次元正面立绘 PNG（512x640）
        let (demo_doc, _, _) = studio_rig::create_demo_rig("拆层原图立绘", None).unwrap();
        let evaluated = studio_rig::eval::RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let demo_png =
            studio_rig::raster::render_frame_png(&demo_doc, &evaluated, 512, 640, None).unwrap();
        let demo_b64 = midi_routes::base64_encode(&demo_png);

        // 1. Bearer 路由 /api/v1/rigs/decompose-image 必须鉴权
        let local_req_body = serde_json::json!({
            "name": "本地极速拆层角色",
            "imageBase64": demo_b64,
            "mode": "local_fast",
            "targetMaxDim": 512
        })
        .to_string();
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/rigs/decompose-image",
            None,
            &local_req_body,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        // 2. 非法格式（GIF 魔数）与互斥输入拦截
        let gif_body = serde_json::json!({
            "imageBase64": midi_routes::base64_encode(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"),
            "mode": "local_fast"
        })
        .to_string();
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/decompose-image",
            None,
            &gif_body,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        let half_gallery_body = serde_json::json!({
            "jobId": Uuid::new_v4().to_string(),
            "mode": "local_fast"
        })
        .to_string();
        let (status, _) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/decompose-image",
            None,
            &half_gallery_body,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());

        // 显式传入越界 targetMaxDim（<256 或 >2048）必须返回 422，严禁静默 clamp
        for bad_dim in [128u32, 4096u32] {
            let bad_dim_body = serde_json::json!({
                "imageBase64": demo_b64,
                "mode": "local_fast",
                "targetMaxDim": bad_dim
            })
            .to_string();
            let (status, resp) = request(
                address,
                "POST",
                "/api/v1/agent/rigs/decompose-image",
                None,
                &bad_dim_body,
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY.as_u16(),
                "targetMaxDim={bad_dim} 应返回 422：{resp}"
            );
        }

        // 3. POST /api/v1/agent/rigs/decompose-image（local_fast 纯单图拆出 16+ 层并原子落盘全部 5 个文件）
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/decompose-image",
            None,
            &local_req_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        let fast_data = json_body(&resp)["data"].clone();
        let fast_pid = fast_data["project"]["id"].as_str().unwrap().to_owned();
        assert_eq!(fast_data["project"]["name"], "本地极速拆层角色");
        assert!(
            fast_data["project"]["stats"]["layerCount"].as_u64().unwrap() >= 16,
            "local_fast 应拆出 >=16 层，实际={}",
            fast_data["project"]["stats"]["layerCount"]
        );
        let fast_rep = &fast_data["decomposeReport"];
        assert_eq!(fast_rep["mode"], "local_fast");
        assert_eq!(fast_rep["hadTransparentBg"], true);
        assert!(fast_rep["layerCount"].as_u64().unwrap() >= 16);
        assert!(fast_rep["cloudProfileUsed"].is_null());
        assert!(fast_rep["cloudModelUsed"].is_null());
        assert_eq!(fast_rep["cloudHits"], 0);
        assert_eq!(fast_rep["cloudFallbacks"], 4);
        assert_eq!(fast_rep["auxReports"].as_array().unwrap().len(), 4);

        let fast_dir = dir.join("rigs").join(&fast_pid);
        assert!(std::fs::read(fast_dir.join("source.png")).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(std::fs::read(fast_dir.join("source.psd")).unwrap().starts_with(b"8BPS"));
        assert!(std::fs::read(fast_dir.join("model.soulrig")).unwrap().starts_with(b"SOULRIG1"));
        assert!(fast_dir.join("meta.json").is_file());
        let saved_report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fast_dir.join("decompose_report.json")).unwrap())
                .unwrap();
        assert_eq!(saved_report["mode"], "local_fast");
        assert_eq!(saved_report["layerCount"], fast_rep["layerCount"]);

        // 验证活动账本已记录 decompose_image
        let (status, act_resp) =
            request(address, "GET", "/api/v1/agent/activity?limit=10", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let acts = json_body(&act_resp)["data"]["entries"].as_array().unwrap().clone();
        assert!(
            acts.iter().any(|e| e["tool"] == "studio_rig_project"
                && e["action"] == "decompose_image"
                && e["targetId"] == fast_pid
                && e["ok"] == true),
            "activity 账本缺少 decompose_image 记录"
        );

        // 4. hybrid_cloud 在无云端渠道配置时优雅降级不崩溃并上报清晰中文 warning
        let hybrid_fallback_body = serde_json::json!({
            "name": "端云无渠道降级角色",
            "imageBase64": demo_b64,
            "mode": "hybrid_cloud",
            "targetMaxDim": 512
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/agent/rigs/decompose-image",
            None,
            &hybrid_fallback_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        let fb_data = json_body(&resp)["data"].clone();
        assert_eq!(fb_data["decomposeReport"]["mode"], "hybrid_cloud");
        assert!(fb_data["decomposeReport"]["cloudProfileUsed"].is_null());
        assert_eq!(fb_data["decomposeReport"]["cloudHits"], 0);
        let fb_warnings = fb_data["decomposeReport"]["warnings"].as_array().unwrap();
        assert!(!fb_warnings.is_empty(), "无云端渠道时必须上报中文降级 warning");
        assert!(fb_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("回退"))));

        // 5. 配置本地 mock OpenAI-compat 图像编辑渠道，端到端实测端云协同并发调度 + 单路容错脱敏
        let mock_secret = format!("{}{}", "sk-mock-decompose-", "never-leak-778899");
        let mock_calls = Arc::new(AtomicUsize::new(0));
        let mock_b64_reply = demo_b64.clone();
        let mock_secret_echo = mock_secret.clone();
        let mock_calls_for_route = mock_calls.clone();
        let mock_app = Router::new().route(
            "/v1/images/edits",
            post(move |_body: axum::body::Bytes| {
                let seq = mock_calls_for_route.fetch_add(1, Ordering::SeqCst);
                let reply_b64 = mock_b64_reply.clone();
                let secret_echo = mock_secret_echo.clone();
                async move {
                    if seq == 0 {
                        // 首路模拟 400 错误并故意回显模拟密钥，验证局部降级且绝不泄露密钥
                        (
                            StatusCode::BAD_REQUEST,
                            Json(serde_json::json!({
                                "error": {
                                    "message": format!("mock slot failure with Bearer {secret_echo}")
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "data": [{ "b64_json": reply_b64 }]
                            })),
                        )
                            .into_response()
                    }
                }
            }),
        );
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let mock_task = tokio::spawn(async move {
            axum::serve(mock_listener, mock_app).await.unwrap();
        });

        core.upsert_profile(
            "gpt-image-2.6-sunburst",
            ProfileUpsertRequest {
                label: "Mock Sunburst Edit".into(),
                provider: "openai-compat".into(),
                base_url: format!("http://{mock_addr}/v1"),
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: serde_json::from_value(serde_json::json!({
                    "gpt-image-2.6-sunburst": {
                        "sizes": ["1024x1024"],
                        "sizeTable": {},
                        "supportsCustomSize": true,
                        "qualities": [],
                        "outputFormats": ["png"],
                        "gifSupport": false,
                        "editSupport": true,
                        "extraBody": null
                    }
                }))
                .unwrap(),
            },
        )
        .unwrap();
        core.store_provider_credential("gpt-image-2.6-sunburst", &mock_secret)
            .unwrap();

        let hybrid_live_body = serde_json::json!({
            "name": "端云协同真实配准角色",
            "imageBase64": demo_b64,
            "mode": "hybrid_cloud",
            "targetMaxDim": 512
        })
        .to_string();
        let (status, resp) = request(
            address,
            "POST",
            "/api/v1/rigs/decompose-image",
            Some("mock-api-token"),
            &hybrid_live_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16(), "{resp}");
        assert!(!resp.contains(&mock_secret), "响应中绝对禁止泄露云端凭据！");
        let live_data = json_body(&resp)["data"].clone();
        let live_rep = &live_data["decomposeReport"];
        assert_eq!(live_rep["mode"], "hybrid_cloud");
        assert_eq!(live_rep["cloudProfileUsed"], "gpt-image-2.6-sunburst");
        assert_eq!(live_rep["cloudModelUsed"], "gpt-image-2.6-sunburst");
        assert!(
            live_rep["cloudHits"].as_u64().unwrap() >= 2,
            "端云协同其余成功槽位应通过 NCC 配准命中 cloud_aligned，report={live_rep}"
        );
        assert!(
            live_rep["cloudFallbacks"].as_u64().unwrap() >= 1,
            "模拟失败的槽位应自然回退本地修复器"
        );
        assert!(
            !live_rep["warnings"].as_array().unwrap().is_empty(),
            "单路失败应记录到 warnings"
        );

        // 核心回归断言 [H2]：端云协同补全走零落库临时通道，拆层完毕后 gallery_recent 严禁多出任何云端补全半成品图！
        let (gal_status, gal_resp) = request(
            address,
            "GET",
            "/api/v1/gallery/recent?limit=32",
            Some("mock-api-token"),
            "",
        )
        .await;
        assert_eq!(gal_status, StatusCode::OK.as_u16(), "{gal_resp}");
        let gal_items = json_body(&gal_resp)["data"]["items"]
            .as_array()
            .expect("gallery_recent.items must be array")
            .clone();
        assert!(
            gal_items.is_empty(),
            "端云拆层临时补全图严禁污染 gallery_recent，实际={gal_items:?}"
        );
        assert!(
            core.gallery_recent(32, None).unwrap().items.is_empty(),
            "core.gallery_recent 必须保持为空"
        );
        assert!(
            !dir.join("assets").exists(),
            "云端盲区补全不得在 assets/ 目录残留任何半成品图像"
        );

        mock_task.abort();
        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn raw_http_request(
        address: SocketAddr,
        method: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let mut has_host = false;
        let mut header_lines = String::new();
        for (k, v) in extra_headers {
            if k.eq_ignore_ascii_case("host") {
                has_host = true;
            }
            header_lines.push_str(&format!("{k}: {v}\r\n"));
        }
        if !has_host {
            header_lines.push_str("Host: 127.0.0.1\r\n");
        }
        let raw = format!(
            "{method} {path} HTTP/1.1\r\n{header_lines}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8(response).unwrap();
        let status = text
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, text)
    }

    fn build_test_app_state(dir: &std::path::Path) -> (AppState, Arc<StudioCore>) {
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: None,
            midi: Arc::new(
                studio_core::midi_service::MidiService::open_at(core.data_dir().to_path_buf())
                    .unwrap(),
            ),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(
                    core.data_dir().to_path_buf(),
                )
                .unwrap(),
            ),
            rig: Arc::new(
                rig_routes::RigService::open_at(core.data_dir().to_path_buf()).unwrap(),
            ),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };
        (state, core)
    }

    #[tokio::test]
    async fn a2_agent_auth_rejects_non_loopback_and_missing_connect_info_with_403() {
        let dir = std::env::temp_dir().join(format!("studio-server-a2-peer-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, core) = build_test_app_state(&dir);

        // 1. 缺失 ConnectInfo 时按 fail-closed 返回 403，绝不静默放行
        let app_without_ci = app_router_with_agent_auth(state.clone(), AgentAuthPolicy::loopback_only());
        let listener_no_ci = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_no_ci = listener_no_ci.local_addr().unwrap();
        let task_no_ci = tokio::spawn(async move {
            axum::serve(listener_no_ci, app_without_ci).await.unwrap();
        });
        let (status_get, _) =
            raw_http_request(addr_no_ci, "GET", "/api/v1/agent/capabilities", &[], "").await;
        assert_eq!(
            status_get,
            StatusCode::FORBIDDEN.as_u16(),
            "missing ConnectInfo must fail-closed with 403"
        );
        let (status_post, _) =
            raw_http_request(addr_no_ci, "POST", "/api/v1/agent/activity/clear", &[], "{}").await;
        assert_eq!(status_post, StatusCode::FORBIDDEN.as_u16());
        task_no_ci.abort();

        // 2. 注入非回环 ConnectInfo（203.0.113.42:54321）时，GET 与 POST 均返回 403
        async fn inject_non_loopback_peer(mut req: Request<Body>, next: Next) -> Response {
            let fake_peer = SocketAddr::from(([203, 0, 113, 42], 54321));
            req.extensions_mut().insert(ConnectInfo(fake_peer));
            next.run(req).await
        }
        let app_non_loopback =
            app_router_with_agent_auth(state, AgentAuthPolicy::loopback_only())
                .layer(middleware::from_fn(inject_non_loopback_peer));
        let listener_remote = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_remote = listener_remote.local_addr().unwrap();
        let task_remote = tokio::spawn(async move {
            axum::serve(listener_remote, app_non_loopback).await.unwrap();
        });
        let (status_get, _) =
            raw_http_request(addr_remote, "GET", "/api/v1/agent/capabilities", &[], "").await;
        assert_eq!(
            status_get,
            StatusCode::FORBIDDEN.as_u16(),
            "non-loopback ConnectInfo must be rejected with 403"
        );
        let (status_post, _) =
            raw_http_request(addr_remote, "POST", "/api/v1/agent/activity/clear", &[], "{}").await;
        assert_eq!(status_post, StatusCode::FORBIDDEN.as_u16());

        task_remote.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a2_agent_auth_tiered_write_token_and_cross_site_rejection() {
        let dir = std::env::temp_dir().join(format!("studio-server-a2-token-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, core) = build_test_app_state(&dir);

        // 验证可选本机 agent-token 文件加载与恒定时间校验
        let file_token = "local-file-agent-token-431";
        std::fs::write(dir.join("agent-token"), format!("  {file_token}\n")).unwrap();
        let file_policy = AgentAuthPolicy::from_token_file(&dir)
            .expect("agent-token file must load write policy");
        assert!(file_policy.summary().contains("file:agent-token"));

        let write_token = "agent-write-secret-v431";
        let policy = AgentAuthPolicy::with_token(write_token, "env:STUDIO_AGENT_TOKEN");
        let app = app_router_with_agent_auth(state, policy);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        // 1. 只读 GET（不带 token）保持 100% 连通，并在响应头诚实声明策略
        let (st, resp) =
            raw_http_request(addr, "GET", "/api/v1/agent/capabilities", &[], "").await;
        assert_eq!(st, StatusCode::OK.as_u16(), "{resp}");
        assert!(
            resp.to_ascii_lowercase()
                .contains("x-studio-agent-auth: loopback-read-open; write=token-required(env:studio_agent_token)"),
            "missing honest X-Studio-Agent-Auth header: {resp}"
        );
        let (st_rigs, _) = raw_http_request(addr, "GET", "/api/v1/agent/rigs", &[], "").await;
        assert_eq!(st_rigs, StatusCode::OK.as_u16());

        // 2. 写接口未带 token / 错 token 必须返回 401
        let (st_no_tok, _) =
            raw_http_request(addr, "POST", "/api/v1/agent/activity/clear", &[], "{}").await;
        assert_eq!(st_no_tok, StatusCode::UNAUTHORIZED.as_u16());

        let (st_bad_bearer, _) = raw_http_request(
            addr,
            "POST",
            "/api/v1/agent/activity/clear",
            &[("Authorization", "Bearer wrong-token")],
            "{}",
        )
        .await;
        assert_eq!(st_bad_bearer, StatusCode::UNAUTHORIZED.as_u16());

        let (st_bad_hdr, _) = raw_http_request(
            addr,
            "POST",
            "/api/v1/agent/activity/clear",
            &[("X-Studio-Agent-Token", "wrong-token")],
            "{}",
        )
        .await;
        assert_eq!(st_bad_hdr, StatusCode::UNAUTHORIZED.as_u16());

        // 3. 写接口携带正确 Authorization: Bearer 或 X-Studio-Agent-Token 均放行
        let (st_ok_bearer, _) = raw_http_request(
            addr,
            "POST",
            "/api/v1/agent/activity/clear",
            &[("Authorization", &format!("Bearer {write_token}"))],
            "{}",
        )
        .await;
        assert_eq!(st_ok_bearer, StatusCode::OK.as_u16());

        let (st_ok_hdr, _) = raw_http_request(
            addr,
            "POST",
            "/api/v1/agent/activity/clear",
            &[("X-Studio-Agent-Token", write_token)],
            "{}",
        )
        .await;
        assert_eq!(st_ok_hdr, StatusCode::OK.as_u16());

        // POST /mcp 同样遵循写操作令牌鉴权
        let mcp_body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let (st_mcp_unauth, _) = raw_http_request(addr, "POST", "/mcp", &[], mcp_body).await;
        assert_eq!(st_mcp_unauth, StatusCode::UNAUTHORIZED.as_u16());
        let (st_mcp_ok, _) = raw_http_request(
            addr,
            "POST",
            "/mcp",
            &[("X-Studio-Agent-Token", write_token)],
            mcp_body,
        )
        .await;
        assert_eq!(st_mcp_ok, StatusCode::OK.as_u16());

        // 4. 跨站 Origin 与 Sec-Fetch-Site: cross-site 与非回环 Host 一律拒绝
        let (st_origin_get, _) = raw_http_request(
            addr,
            "GET",
            "/api/v1/agent/capabilities",
            &[("Origin", "https://evil.example")],
            "",
        )
        .await;
        assert_eq!(st_origin_get, StatusCode::UNAUTHORIZED.as_u16());

        let (st_origin_post, _) = raw_http_request(
            addr,
            "POST",
            "/api/v1/agent/activity/clear",
            &[
                ("Origin", "https://evil.example"),
                ("X-Studio-Agent-Token", write_token),
            ],
            "{}",
        )
        .await;
        assert_eq!(st_origin_post, StatusCode::UNAUTHORIZED.as_u16());

        let (st_sfs_get, _) = raw_http_request(
            addr,
            "GET",
            "/api/v1/agent/capabilities",
            &[("Sec-Fetch-Site", "cross-site")],
            "",
        )
        .await;
        assert_eq!(st_sfs_get, StatusCode::FORBIDDEN.as_u16());

        let (st_bad_host, _) = raw_http_request(
            addr,
            "GET",
            "/api/v1/agent/capabilities",
            &[("Host", "rebind.evil.example:47321")],
            "",
        )
        .await;
        assert_eq!(st_bad_host, StatusCode::UNAUTHORIZED.as_u16());

        // [::1] 无端口与带端口均应被识别为合法回环 Host
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("[::1]:47321"));
        assert!(!is_loopback_host("evil.example:47321"));
        let (st_v6_host, _) = raw_http_request(
            addr,
            "GET",
            "/api/v1/agent/capabilities",
            &[("Host", "[::1]")],
            "",
        )
        .await;
        assert_eq!(st_v6_host, StatusCode::OK.as_u16());

        task.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
