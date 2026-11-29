mod comfy_routes;
mod prompt_routes;
mod video_routes;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Serialize;
use std::{net::SocketAddr, sync::Arc};
use studio_api::{
    ApiError, ApiErrorCode, CapabilitiesResponse, CapabilityStatus, ErrorEnvelope, HealthResponse, ImageEditMetadata,
    ImageEditRequest, ImageGenerateRequest, ImageInput, JobReceipt, ProfileListResponse,
    ProfileUpsertRequest, ProviderCredentialRequest, SuccessEnvelope, validate_gif_options,
};
use studio_core::{CoreError, StudioCore};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Clone)]
struct AppState {
    core: Arc<StudioCore>,
    comfy: comfy_routes::ComfyRouteState,
    video: Option<video_routes::VideoRouteState>,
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
    let asset = state.core.image_asset_path(job_id, asset_id)
        .map_err(|error| map_core_error(error, request_id))?;
    let Some((path, media_type)) = asset else {
        if let Some(video) = &state.video {
            return Ok(video_routes::video_asset_download_response(&video.video, job_id, asset_id, request_id).await);
        }
        return Err(HttpApiError::new(StatusCode::NOT_FOUND, request_id, ApiErrorCode::JobNotFound, "Asset not found", false));
    };
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                request_id,
                ApiErrorCode::InternalError,
                "Image asset could not be read",
                false,
            )
        })?
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::NOT_FOUND,
                request_id,
                ApiErrorCode::JobNotFound,
                "Image asset not found",
                false,
            )
        })?;
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            request_id,
            ApiErrorCode::InternalError,
            "Image asset has an invalid media type",
            false,
        )
    })?;
    let content_length = HeaderValue::from_str(&bytes.len().to_string()).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            request_id,
            ApiErrorCode::InternalError,
            "Image asset size is invalid",
            false,
        )
    })?;
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, content_length);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn root() -> &'static str {
    "dsh-creative-studio Core API v1"
}

fn app_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/v1/capabilities", get(capabilities))
        .route("/api/v1/profiles", get(profiles))
        .route("/api/v1/images/generate", post(generate_image))
        .route("/api/v1/images/edit", post(edit_image))
        .route("/api/v1/jobs/{id}", get(job_status))
        .route("/api/v1/jobs/{id}/assets/{asset_id}", get(asset_download))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    let admin = Router::new()
        .route("/api/v1/profiles/{id}", put(upsert_profile))
        .route(
            "/api/v1/profiles/{id}/credential",
            put(put_profile_credential).delete(delete_profile_credential),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authorize_admin,
        ));
    let video = state.video.clone();
    let router = Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .merge(protected)
        .merge(admin)
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
        .with_state::<()>(state.clone())
        .merge(prompt_routes::router(state.core.clone()))
        .merge(comfy_routes::router_with_state(state.comfy.clone()));
    match video {
        Some(state) => router.merge(video_routes::router_with_state(state)),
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
    let state = AppState { core, comfy, video };
    let app = app_router(state);
    let port = std::env::var("CREATIVE_STUDIO_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(47321);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(port = port, "Studio Core listening on loopback");
    axum::serve(listener, app)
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
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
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
}
