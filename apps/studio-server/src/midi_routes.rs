use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use studio_api::{ApiError, ApiErrorCode, VideoAudioClip};
pub use studio_core::midi_service::{
    MidiEdit, MidiProject, MidiProjectCreateRequest, MidiProjectUpdateRequest, MidiService,
    MidiServiceError, MidiTemplateInfo, RenderedMidiAudio,
};
use studio_core::{
    StudioCore,
    video_service::{VideoEdit, VideoProject, VideoService, VideoServiceError},
};
use uuid::Uuid;

pub(crate) const MAX_IMPORT_SMF_BYTES: usize = 4 * 1024 * 1024;
const MAX_MIDI_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_SEND_TO_VIDEO_VOLUME: f32 = 0.85;

#[derive(Clone)]
pub struct MidiRouteState {
    pub core: Arc<StudioCore>,
    pub midi: Arc<MidiService>,
    pub video: Option<Arc<VideoService>>,
}

#[derive(Debug)]
pub(crate) struct HttpApiError {
    status: StatusCode,
    request_id: Uuid,
    pub(crate) error: ApiError,
}

impl HttpApiError {
    pub(crate) fn new(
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MidiSuccessEnvelope<T> {
    ok: bool,
    request_id: Uuid,
    status: &'static str,
    data: T,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MidiErrorEnvelope {
    ok: bool,
    request_id: Uuid,
    error: ApiError,
}

impl IntoResponse for HttpApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(MidiErrorEnvelope {
                ok: false,
                request_id: self.request_id,
                error: self.error,
            }),
        )
            .into_response()
    }
}

fn request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn success<T: Serialize>(id: Uuid, data: T) -> Json<MidiSuccessEnvelope<T>> {
    Json(MidiSuccessEnvelope {
        ok: true,
        request_id: id,
        status: "succeeded",
        data,
    })
}

pub(crate) fn map_midi_error(error: MidiServiceError, id: Uuid) -> HttpApiError {
    match error {
        MidiServiceError::NotFound(message) => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            if message.trim().is_empty() {
                "MIDI resource was not found".to_owned()
            } else {
                message
            },
            false,
        ),
        MidiServiceError::InvalidRequest(message) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            if message.trim().is_empty() {
                "MIDI request is invalid".to_owned()
            } else {
                message
            },
            false,
        ),
        MidiServiceError::Io(_) | MidiServiceError::Db(_) | MidiServiceError::Json(_) => {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI service operation failed",
                false,
            )
        }
    }
}

fn map_video_error(error: VideoServiceError, id: Uuid) -> HttpApiError {
    match error {
        VideoServiceError::ProjectNotFound
        | VideoServiceError::MediaNotFound
        | VideoServiceError::AssetNotFound
        | VideoServiceError::ExportJobNotFound => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "Video resource was not found",
            false,
        ),
        VideoServiceError::InvalidRequest(message) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        ),
        VideoServiceError::InvalidMedia | VideoServiceError::IdempotencyConflict => {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "Video request is invalid",
                false,
            )
        }
        VideoServiceError::ToolUnavailable => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "FFmpeg or ffprobe is unavailable",
            true,
        ),
        VideoServiceError::ToolTimeout => HttpApiError::new(
            StatusCode::BAD_GATEWAY,
            id,
            ApiErrorCode::UpstreamError,
            "FFmpeg operation timed out",
            true,
        ),
        VideoServiceError::ToolFailed(_) | VideoServiceError::EmptyOutput => HttpApiError::new(
            StatusCode::BAD_GATEWAY,
            id,
            ApiErrorCode::UpstreamError,
            "FFmpeg could not complete the audio import operation",
            true,
        ),
        VideoServiceError::Io(_)
        | VideoServiceError::Storage(_)
        | VideoServiceError::Json(_)
        | VideoServiceError::Lock => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Video operation failed",
            false,
        ),
    }
}

pub(crate) fn validate_identifier(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let invalid = trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#') || b < 0x20 || b == 0x7f);
    if invalid {
        return Err(format!(
            "{label} 不合法：必须为 1-128 字符的标识符，且不能包含路径分隔符"
        ));
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Base64DecodeError {
    Invalid,
    TooLarge,
}

/// 标准 RFC 4648 Base64 编码（零新增依赖，离线可构建）。
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// 有界标准 Base64 解码：忽略 ASCII 空白，严格校验字符与填充，超过 `max_bytes` 立即中断拒绝。
pub(crate) fn base64_decode_bounded(
    input: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, Base64DecodeError> {
    fn decode_char(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::new();
    let mut group = [0u8; 4];
    let mut g_len = 0usize;
    let mut saw_padding = false;

    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if saw_padding {
            return Err(Base64DecodeError::Invalid);
        }
        group[g_len] = byte;
        g_len += 1;
        if g_len == 4 {
            let a = decode_char(group[0]).ok_or(Base64DecodeError::Invalid)?;
            let b = decode_char(group[1]).ok_or(Base64DecodeError::Invalid)?;
            match (group[2], group[3]) {
                (b'=', b'=') => {
                    if (b & 0x0f) != 0 {
                        return Err(Base64DecodeError::Invalid);
                    }
                    if out.len().saturating_add(1) > max_bytes {
                        return Err(Base64DecodeError::TooLarge);
                    }
                    out.push((a << 2) | (b >> 4));
                    saw_padding = true;
                }
                (b'=', _) => return Err(Base64DecodeError::Invalid),
                (c_byte, b'=') => {
                    let c = decode_char(c_byte).ok_or(Base64DecodeError::Invalid)?;
                    if (c & 0x03) != 0 {
                        return Err(Base64DecodeError::Invalid);
                    }
                    if out.len().saturating_add(2) > max_bytes {
                        return Err(Base64DecodeError::TooLarge);
                    }
                    out.push((a << 2) | (b >> 4));
                    out.push((b << 4) | (c >> 2));
                    saw_padding = true;
                }
                (c_byte, d_byte) => {
                    let c = decode_char(c_byte).ok_or(Base64DecodeError::Invalid)?;
                    let d = decode_char(d_byte).ok_or(Base64DecodeError::Invalid)?;
                    if out.len().saturating_add(3) > max_bytes {
                        return Err(Base64DecodeError::TooLarge);
                    }
                    out.push((a << 2) | (b >> 4));
                    out.push((b << 4) | (c >> 2));
                    out.push((c << 6) | d);
                }
            }
            g_len = 0;
        }
    }

    if g_len != 0 {
        return Err(Base64DecodeError::Invalid);
    }
    Ok(out)
}

fn project_display_name(project: &MidiProject) -> String {
    let raw = serde_json::to_value(project)
        .ok()
        .and_then(|value| {
            value
                .get("name")
                .or_else(|| value.get("title"))
                .and_then(|field| field.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .take(180)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "MIDI 配乐".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn safe_ascii_stem(name: &str, fallback_id: &str) -> String {
    let mut stem = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            stem.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, '-' | '_' | ' ') && !stem.is_empty() && !prev_dash {
            stem.push('-');
            prev_dash = true;
        }
        if stem.len() >= 48 {
            break;
        }
    }
    let trimmed = stem.trim_matches('-');
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let fallback: String = fallback_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .take(32)
        .collect();
    if fallback.is_empty() {
        "midi-project".to_owned()
    } else {
        format!("midi-{fallback}")
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatQuery {
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiTemplatesResponse {
    pub templates: Vec<MidiTemplateInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiProjectsResponse {
    pub projects: Vec<MidiProject>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiDeleteResponse {
    pub deleted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderWavJsonResponse {
    pub wav_base64: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub beat_markers_ms: Vec<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportMidJsonResponse {
    pub mid_base64: String,
    pub bytes: usize,
    pub filename: String,
    pub media_type: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendToVideoRequest {
    pub video_project_id: String,
    #[serde(default)]
    pub start_ms: Option<u64>,
    #[serde(default)]
    pub volume: Option<f32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendToVideoResponse {
    pub video_project: VideoProject,
    pub audio_id: String,
    pub duration_ms: u64,
    pub beat_markers_ms: Vec<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportMidRequest {
    #[serde(default)]
    pub name: Option<String>,
    pub mid_base64: String,
}

/// Bearer 鉴权 MIDI 路由组（`/api/v1/midi/...`）。
pub fn router_with_state(state: MidiRouteState) -> Router {
    Router::new()
        .route("/api/v1/midi/templates", get(list_templates))
        .route(
            "/api/v1/midi/projects",
            get(list_projects).post(create_project),
        )
        .route("/api/v1/midi/projects/import-mid", post(import_mid))
        .route(
            "/api/v1/midi/projects/{id}",
            get(get_project).put(save_project).delete(delete_project),
        )
        .route("/api/v1/midi/projects/{id}/edits", post(edit_project))
        .route("/api/v1/midi/projects/{id}/undo", post(undo_project))
        .route("/api/v1/midi/projects/{id}/redo", post(redo_project))
        .route("/api/v1/midi/projects/{id}/render-wav", post(render_wav))
        .route(
            "/api/v1/midi/projects/{id}/send-to-video",
            post(send_to_video),
        )
        .route("/api/v1/midi/projects/{id}/export-mid", get(export_mid))
        .layer(DefaultBodyLimit::max(MAX_MIDI_HTTP_BODY_BYTES))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

/// 本机 Agent 通道同构 MIDI 路由组（`/api/v1/agent/midi/...`，由 main.rs 挂载 `authorize_agent` 守卫）。
pub fn agent_router_with_state(state: MidiRouteState) -> Router {
    Router::new()
        .route("/api/v1/agent/midi/templates", get(list_templates))
        .route(
            "/api/v1/agent/midi/projects",
            get(list_projects).post(create_project),
        )
        .route("/api/v1/agent/midi/projects/import-mid", post(import_mid))
        .route(
            "/api/v1/agent/midi/projects/{id}",
            get(get_project).put(save_project).delete(delete_project),
        )
        .route("/api/v1/agent/midi/projects/{id}/edits", post(edit_project))
        .route("/api/v1/agent/midi/projects/{id}/undo", post(undo_project))
        .route("/api/v1/agent/midi/projects/{id}/redo", post(redo_project))
        .route(
            "/api/v1/agent/midi/projects/{id}/render-wav",
            post(render_wav),
        )
        .route(
            "/api/v1/agent/midi/projects/{id}/send-to-video",
            post(send_to_video),
        )
        .route(
            "/api/v1/agent/midi/projects/{id}/export-mid",
            get(export_mid),
        )
        .layer(DefaultBodyLimit::max(MAX_MIDI_HTTP_BODY_BYTES))
        .with_state(state)
}

async fn authorize(
    State(state): State<MidiRouteState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let id = request_id(request.headers());
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| state.core.authorize_bearer(token));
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

async fn list_templates(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
) -> Result<Json<MidiSuccessEnvelope<MidiTemplatesResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let midi = state.midi.clone();
    let templates = tokio::task::spawn_blocking(move || midi.list_templates())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI templates worker failed",
                false,
            )
        })?;
    Ok(success(id, MidiTemplatesResponse { templates }))
}

async fn list_projects(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
) -> Result<Json<MidiSuccessEnvelope<MidiProjectsResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let midi = state.midi.clone();
    let projects = tokio::task::spawn_blocking(move || midi.list_projects())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project list worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, MidiProjectsResponse { projects }))
}

async fn create_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Json(req): Json<MidiProjectCreateRequest>,
) -> Result<(StatusCode, Json<MidiSuccessEnvelope<MidiProject>>), HttpApiError> {
    let id = request_id(&headers);
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.create_project(req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project create worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok((StatusCode::CREATED, success(id, project)))
}

async fn get_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<MidiSuccessEnvelope<MidiProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.get_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project query worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, project))
}

async fn save_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(update): Json<MidiProjectUpdateRequest>,
) -> Result<Json<MidiSuccessEnvelope<MidiProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.save_project(&project_id, update))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project save worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, project))
}

async fn delete_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<MidiSuccessEnvelope<MidiDeleteResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let deleted = tokio::task::spawn_blocking(move || midi.delete_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project delete worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, MidiDeleteResponse { deleted }))
}

async fn edit_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(edit): Json<MidiEdit>,
) -> Result<Json<MidiSuccessEnvelope<MidiProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.edit_project(&project_id, edit))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project edit worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, project))
}

async fn undo_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<MidiSuccessEnvelope<MidiProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.undo_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project undo worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, project))
}

async fn redo_project(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<MidiSuccessEnvelope<MidiProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let midi = state.midi.clone();
    let project = tokio::task::spawn_blocking(move || midi.redo_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI project redo worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))?;
    Ok(success(id, project))
}

async fn render_wav(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Query(query): Query<FormatQuery>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let as_json = match query.format.as_deref().map(str::trim) {
        None | Some("") => false,
        Some(f) if f.eq_ignore_ascii_case("json") => true,
        Some(f)
            if f.eq_ignore_ascii_case("wav")
                || f.eq_ignore_ascii_case("raw")
                || f.eq_ignore_ascii_case("binary") =>
        {
            false
        }
        Some(_) => {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "format must be 'wav' or 'json'",
                false,
            ));
        }
    };

    let midi = state.midi.clone();
    let rendered: RenderedMidiAudio =
        tokio::task::spawn_blocking(move || midi.render_wav(&project_id))
            .await
            .map_err(|_| {
                HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    "MIDI render-wav worker failed",
                    false,
                )
            })?
            .map_err(|error| map_midi_error(error, id))?;

    if as_json {
        let payload = RenderWavJsonResponse {
            wav_base64: base64_encode(&rendered.wav_bytes),
            sample_rate: rendered.sample_rate,
            channels: rendered.channels,
            duration_ms: rendered.duration_ms,
            beat_markers_ms: rendered.beat_markers_ms,
        };
        return Ok(success(id, payload).into_response());
    }

    let content_length = rendered.wav_bytes.len().to_string();
    let duration_header = rendered.duration_ms.to_string();
    let mut response = Response::new(Body::from(rendered.wav_bytes));
    let headers_out = response.headers_mut();
    headers_out.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    if let Ok(value) = HeaderValue::from_str(&content_length) {
        headers_out.insert(header::CONTENT_LENGTH, value);
    }
    if let Ok(value) = HeaderValue::from_str(&duration_header) {
        headers_out.insert("x-audio-duration-ms", value);
    }
    headers_out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(crate) async fn send_to_video_inner(
    midi: Arc<MidiService>,
    video: Option<Arc<VideoService>>,
    midi_project_id: String,
    req: SendToVideoRequest,
    id: Uuid,
) -> Result<SendToVideoResponse, HttpApiError> {
    let midi_project_id = validate_identifier(&midi_project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let video_project_id =
        validate_identifier(&req.video_project_id, "videoProjectId").map_err(|message| {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                message,
                false,
            )
        })?;
    let volume = req.volume.unwrap_or(DEFAULT_SEND_TO_VIDEO_VOLUME);
    if !volume.is_finite() || !(0.0..=2.0).contains(&volume) {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "volume must be finite and between 0.0 and 2.0",
            false,
        ));
    }
    let start_ms = req.start_ms.unwrap_or(0);
    let Some(video_service) = video else {
        return Err(HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "Video service is unavailable",
            false,
        ));
    };

    tokio::task::spawn_blocking(move || {
        // 先验证目标视频工程存在，避免无意义渲染大音频。
        let _ = video_service
            .get_project(&video_project_id)
            .map_err(|error| map_video_error(error, id))?;
        let midi_project = midi
            .get_project(&midi_project_id)
            .map_err(|error| map_midi_error(error, id))?;
        let display_name = project_display_name(&midi_project);
        let rendered = midi
            .render_wav(&midi_project_id)
            .map_err(|error| map_midi_error(error, id))?;

        let wav_filename = format!("{}.wav", safe_ascii_stem(&display_name, &midi_project_id));
        let media = video_service
            .import_audio_file(&wav_filename, &rendered.wav_bytes)
            .map_err(|error| map_video_error(error, id))?;

        let audio_id = Uuid::new_v4().to_string();
        let source_duration_ms = media.duration_ms.unwrap_or(rendered.duration_ms).max(1);
        let audio = VideoAudioClip {
            id: audio_id.clone(),
            media_id: media.media_id,
            name: display_name,
            source_duration_ms,
            start_ms,
            in_ms: 0,
            out_ms: source_duration_ms,
            volume,
            fade_in_ms: 0,
            fade_out_ms: 0,
        };
        let video_project = video_service
            .edit_project(&video_project_id, VideoEdit::AddAudio { audio })
            .map_err(|error| map_video_error(error, id))?;

        Ok(SendToVideoResponse {
            video_project,
            audio_id,
            duration_ms: rendered.duration_ms,
            beat_markers_ms: rendered.beat_markers_ms,
        })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "MIDI send-to-video worker failed",
            false,
        )
    })?
}

async fn send_to_video(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<SendToVideoRequest>,
) -> Result<Json<MidiSuccessEnvelope<SendToVideoResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let outcome =
        send_to_video_inner(state.midi.clone(), state.video.clone(), project_id, req, id).await?;
    Ok(success(id, outcome))
}

async fn export_mid(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Query(query): Query<FormatQuery>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let as_json = match query.format.as_deref().map(str::trim) {
        None | Some("") => false,
        Some(f) if f.eq_ignore_ascii_case("json") => true,
        Some(f)
            if f.eq_ignore_ascii_case("mid")
                || f.eq_ignore_ascii_case("midi")
                || f.eq_ignore_ascii_case("raw")
                || f.eq_ignore_ascii_case("binary") =>
        {
            false
        }
        Some(_) => {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "format must be 'mid' or 'json'",
                false,
            ));
        }
    };

    let midi = state.midi.clone();
    let pid_for_work = project_id.clone();
    let (bytes, filename) = tokio::task::spawn_blocking(move || {
        let project = midi.get_project(&pid_for_work)?;
        let stem = safe_ascii_stem(&project_display_name(&project), &pid_for_work);
        let bytes = midi.export_smf(&pid_for_work)?;
        Ok::<_, MidiServiceError>((bytes, format!("{stem}.mid")))
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "MIDI export-mid worker failed",
            false,
        )
    })?
    .map_err(|error| map_midi_error(error, id))?;

    if as_json {
        let payload = ExportMidJsonResponse {
            mid_base64: base64_encode(&bytes),
            bytes: bytes.len(),
            filename,
            media_type: "audio/midi",
        };
        return Ok(success(id, payload).into_response());
    }

    let content_length = bytes.len().to_string();
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut response = Response::new(Body::from(bytes));
    let headers_out = response.headers_mut();
    headers_out.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/midi"));
    if let Ok(value) = HeaderValue::from_str(&content_length) {
        headers_out.insert(header::CONTENT_LENGTH, value);
    }
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers_out.insert(header::CONTENT_DISPOSITION, value);
    }
    headers_out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub(crate) async fn import_mid_inner(
    midi: Arc<MidiService>,
    req: ImportMidRequest,
    id: Uuid,
) -> Result<MidiProject, HttpApiError> {
    let bytes = base64_decode_bounded(&req.mid_base64, MAX_IMPORT_SMF_BYTES).map_err(|err| {
        match err {
            Base64DecodeError::TooLarge => HttpApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                id,
                ApiErrorCode::InvalidRequest,
                "MIDI file exceeds 4 MiB limit",
                false,
            ),
            Base64DecodeError::Invalid => HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "midBase64 is not valid base64",
                false,
            ),
        }
    })?;
    if bytes.is_empty() {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "MIDI file is empty",
            false,
        ));
    }
    let name = req
        .name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    tokio::task::spawn_blocking(move || midi.import_smf(name, &bytes))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "MIDI import-mid worker failed",
                false,
            )
        })?
        .map_err(|error| map_midi_error(error, id))
}

async fn import_mid(
    State(state): State<MidiRouteState>,
    headers: HeaderMap,
    Json(req): Json<ImportMidRequest>,
) -> Result<(StatusCode, Json<MidiSuccessEnvelope<MidiProject>>), HttpApiError> {
    let id = request_id(&headers);
    let project = import_mid_inner(state.midi.clone(), req, id).await?;
    Ok((StatusCode::CREATED, success(id, project)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encode_and_decode_roundtrip_and_bounds() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");

        assert_eq!(base64_decode_bounded("", 16).unwrap(), b"");
        assert_eq!(base64_decode_bounded("Zg==", 16).unwrap(), b"f");
        assert_eq!(base64_decode_bounded("Zm8=", 16).unwrap(), b"fo");
        assert_eq!(base64_decode_bounded("Zm9v\r\nYmFy ", 16).unwrap(), b"foobar");

        assert_eq!(
            base64_decode_bounded("Zm9vYmFy", 5),
            Err(Base64DecodeError::TooLarge)
        );
        assert_eq!(
            base64_decode_bounded("abc", 16),
            Err(Base64DecodeError::Invalid)
        );
        assert_eq!(
            base64_decode_bounded("Zm==", 16),
            Err(Base64DecodeError::Invalid)
        );
        assert_eq!(
            base64_decode_bounded("Zg==AAAA", 16),
            Err(Base64DecodeError::Invalid)
        );
    }

    #[test]
    fn identifier_and_filename_helpers_block_traversal_and_unsafe_chars() {
        assert_eq!(validate_identifier("midi-1", "projectId").unwrap(), "midi-1");
        for bad in ["", "   ", ".", "..", "../secret", "a/b", "a\\b", "a?x", "a#y", "a\0b"] {
            assert!(validate_identifier(bad, "projectId").is_err(), "expected err for {bad:?}");
        }
        assert!(validate_identifier(&"a".repeat(129), "projectId").is_err());

        assert_eq!(safe_ascii_stem("Cyber Neon Beat!", "id-1"), "cyber-neon-beat");
        assert_eq!(safe_ascii_stem("月夜古琴", "proj_01"), "midi-proj_01");
        assert_eq!(safe_ascii_stem("!!!", "///"), "midi-project");
    }

    async fn raw_http(
        address: std::net::SocketAddr,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, String, Vec<u8>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let auth = token
            .map(|value| format!("Authorization: Bearer {value}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(raw.len());
        let header_text = String::from_utf8_lossy(&raw[..split]).into_owned();
        let body_bytes = if split + 4 <= raw.len() {
            raw[split + 4..].to_vec()
        } else {
            Vec::new()
        };
        let status = header_text
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, header_text, body_bytes)
    }

    fn parse_json_bytes(bytes: &[u8]) -> serde_json::Value {
        let text = String::from_utf8_lossy(bytes);
        let start = text.find(['{', '[']).unwrap_or(0);
        let end = text.rfind(['}', ']']).map(|i| i + 1).unwrap_or(text.len());
        serde_json::from_str(&text[start..end]).unwrap()
    }

    #[tokio::test]
    async fn midi_routes_cover_bearer_agent_crud_edits_undo_redo_render_wav_smf_and_send_to_video() {
        let dir = std::env::temp_dir().join(format!("studio-midi-routes-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "midi-api-token", "midi-admin-token")
                .unwrap(),
        );
        let midi = Arc::new(MidiService::open_at(dir.clone()).unwrap());
        let video = Arc::new(
            VideoService::open_at(dir.clone(), studio_core::video_service::VideoConfig::default())
                .unwrap(),
        );
        let state = MidiRouteState {
            core: core.clone(),
            midi: midi.clone(),
            video: Some(video.clone()),
        };
        let app = Router::new()
            .merge(router_with_state(state.clone()))
            .merge(agent_router_with_state(state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // 1. Bearer 鉴权拦截与放行
        let (status, _, _) = raw_http(address, "GET", "/api/v1/midi/templates", None, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        let (status, _, body) = raw_http(
            address,
            "GET",
            "/api/v1/midi/templates",
            Some("midi-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let tpl_json = parse_json_bytes(&body);
        assert_eq!(tpl_json["ok"], true);
        let templates = tpl_json["data"]["templates"].as_array().unwrap();
        assert!(!templates.is_empty());
        let first_tpl_id = templates[0]["id"].as_str().unwrap().to_owned();

        // 2. Agent 通道创建工程（使用内置模板）
        let create_body = serde_json::json!({
            "name": "月下独奏",
            "bpm": 108.0,
            "templateId": first_tpl_id
        })
        .to_string();
        let (status, _, body) = raw_http(
            address,
            "POST",
            "/api/v1/agent/midi/projects",
            None,
            &create_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16());
        let created = parse_json_bytes(&body);
        assert_eq!(created["ok"], true);
        let pid = created["data"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["data"]["name"], "月下独奏");

        // 3. 列表与详情
        let (status, _, body) =
            raw_http(address, "GET", "/api/v1/agent/midi/projects", None, "").await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let listed = parse_json_bytes(&body);
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["data"]["projects"].as_array().unwrap().len(), 1);

        let (status, _, body) = raw_http(
            address,
            "GET",
            &format!("/api/v1/agent/midi/projects/{pid}"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(parse_json_bytes(&body)["data"]["id"], pid);

        // 4. PUT 保存 + POST edits + undo + redo
        let (status, _, body) = raw_http(
            address,
            "PUT",
            &format!("/api/v1/agent/midi/projects/{pid}"),
            None,
            r#"{"name":"月下独奏 v2","bpm":116}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(parse_json_bytes(&body)["data"]["name"], "月下独奏 v2");

        let (status, _, body) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/edits"),
            None,
            r#"{"operation":"set_meta","bpm":124}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(parse_json_bytes(&body)["data"]["bpm"], 124.0);

        let (status, _, body) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/undo"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let undone = parse_json_bytes(&body);
        assert_eq!(undone["data"]["bpm"], 116.0);
        assert_eq!(undone["data"]["canRedo"], true);

        let (status, _, body) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/redo"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(parse_json_bytes(&body)["data"]["bpm"], 124.0);

        // 5. render-wav: 原始 audio/wav + X-Audio-Duration-Ms，以及 ?format=json
        let (status, headers, wav_bytes) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/render-wav"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(headers.to_ascii_lowercase().contains("content-type: audio/wav"));
        assert!(headers.to_ascii_lowercase().contains("x-audio-duration-ms:"));
        assert!(wav_bytes.starts_with(b"RIFF"));

        let (status, _, body) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/render-wav?format=json"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let wav_json = parse_json_bytes(&body);
        assert_eq!(wav_json["ok"], true);
        assert!(wav_json["data"]["durationMs"].as_u64().unwrap() > 0);
        assert!(!wav_json["data"]["wavBase64"].as_str().unwrap().is_empty());
        assert!(wav_json["data"]["beatMarkersMs"].is_array());

        // 6. export-mid（二进制 + Content-Disposition）& import-mid 往返
        let (status, headers, smf_bytes) = raw_http(
            address,
            "GET",
            &format!("/api/v1/agent/midi/projects/{pid}/export-mid"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert!(headers.to_ascii_lowercase().contains("content-type: audio/midi"));
        assert!(headers.to_ascii_lowercase().contains("content-disposition: attachment; filename=\""));
        assert!(smf_bytes.starts_with(b"MThd"));

        let import_body = serde_json::json!({
            "name": "导入回环测试",
            "midBase64": base64_encode(&smf_bytes)
        })
        .to_string();
        let (status, _, body) = raw_http(
            address,
            "POST",
            "/api/v1/agent/midi/projects/import-mid",
            None,
            &import_body,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16());
        let imported = parse_json_bytes(&body);
        assert_eq!(imported["ok"], true);
        assert_eq!(imported["data"]["name"], "导入回环测试");
        let imported_id = imported["data"]["id"].as_str().unwrap().to_owned();

        // 7. send-to-video：注入视频工程 A1 音轨（当本机 ffprobe 可用时验证完整成功路径，否则验证结构化 ToolUnavailable 503）
        let vproj = video.create_project("MIDI 联动视频").unwrap();
        let send_body = serde_json::json!({
            "videoProjectId": vproj.id,
            "startMs": 250,
            "volume": 0.8
        })
        .to_string();
        let (status, _, body) = raw_http(
            address,
            "POST",
            &format!("/api/v1/agent/midi/projects/{pid}/send-to-video"),
            None,
            &send_body,
        )
        .await;
        if video.capability().available == Some(true) {
            assert_eq!(status, StatusCode::OK.as_u16(), "send-to-video failed: {}", String::from_utf8_lossy(&body));
            let sent = parse_json_bytes(&body);
            assert_eq!(sent["ok"], true);
            assert!(!sent["data"]["audioId"].as_str().unwrap().is_empty());
            assert_eq!(sent["data"]["videoProject"]["audioClips"].as_array().unwrap().len(), 1);
            assert_eq!(sent["data"]["videoProject"]["audioClips"][0]["startMs"], 250);
            assert!(sent["data"]["durationMs"].as_u64().unwrap() > 0);
            assert!(sent["data"]["beatMarkersMs"].is_array());
        } else {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE.as_u16());
        }

        // 8. 删除
        let (status, _, body) = raw_http(
            address,
            "DELETE",
            &format!("/api/v1/agent/midi/projects/{imported_id}"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        assert_eq!(parse_json_bytes(&body)["data"]["deleted"], true);

        task.abort();
        drop(video);
        drop(midi);
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
