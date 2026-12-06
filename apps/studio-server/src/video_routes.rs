use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};
use studio_api::{
    ApiError, ApiErrorCode, CapabilityStatus, ErrorEnvelope, HtmlAnimationRenderRequest,
    HtmlAnimationTemplate, JobReceipt, KenBurnsMotion, SuccessEnvelope, VideoAudioClip,
    VideoCanvasSpec, VideoGenerateRequest, VideoPipClip, VideoTextOverlay,
};
use studio_core::tts_service::{TtsError, TtsProviderKind, TtsSynthesizeRequest, TtsVoiceInfo};
pub use studio_core::video_service::{
    AddVideoClipRequest, ProjectPreviewStrip, VideoConfig, VideoEdit, VideoExportRequest,
    VideoHardwareInfo, VideoMediaRef, VideoProject, VideoProjectCreateRequest, VideoService,
    VideoServiceError,
};
use studio_core::{CoreError, StudioCore};
use tokio::sync::mpsc;
use uuid::Uuid;

const DEFAULT_MAX_MEDIA_BYTES: u64 = 50 * 1024 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024 * 1024;
const FILE_STREAM_CHUNK_BYTES: usize = 256 * 1024;
const MAX_BATCH_EDITS: usize = 256;

/// Route-owned configuration. Export is deliberately disabled unless enabled in video.json or toggled via /api/v1/video/config.
#[derive(Clone)]
pub struct VideoRouteState {
    pub core: Arc<StudioCore>,
    pub video: Arc<VideoService>,
    pub export_enabled: bool,
    /// 0 = 沿用 export_enabled；1 = 强制关闭；2 = 强制开启（支持运行时热切换）
    export_override: Arc<AtomicU8>,
    pub max_media_bytes: u64,
}

impl VideoRouteState {
    pub fn is_export_enabled(&self) -> bool {
        match self.export_override.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => self.export_enabled,
        }
    }

    pub fn set_export_enabled(&self, enabled: bool) -> Result<(), io::Error> {
        self.export_override
            .store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
        let config_path = self.core.data_dir().join("video.json");
        let mut root: serde_json::Value = match std::fs::read_to_string(&config_path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({})),
            Err(_) => serde_json::json!({}),
        };
        if let Some(obj) = root.as_object_mut() {
            obj.insert("allowExport".to_owned(), serde_json::Value::Bool(enabled));
        } else {
            root = serde_json::json!({ "allowExport": enabled });
        }
        let encoded = serde_json::to_string_pretty(&root)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        std::fs::write(&config_path, encoded)
    }

    pub fn capability_status(&self) -> CapabilityStatus {
        let enabled = self.is_export_enabled();
        let ffmpeg_ok = self.video.capability().available == Some(true);
        let html_cap = studio_core::html_anim_service::HtmlAnimService::new(
            self.core.data_dir().to_path_buf(),
        )
        .capability_status();
        CapabilityStatus {
            configured: true,
            available: Some(enabled && ffmpeg_ok),
            reason: Some(if enabled && ffmpeg_ok {
                format!(
                    "Video service is ready; export is enabled; HTML animation: {}",
                    if html_cap.available { "ready" } else { "unavailable" }
                )
            } else if !enabled {
                "Video service is ready; export is disabled by allowExport".into()
            } else {
                "FFmpeg or ffprobe is unavailable".into()
            }),
            observed_at: None,
        }
    }
}

#[derive(Debug)]
#[allow(dead_code)]
pub enum VideoRouteInitError {
    Io(io::Error),
    Json(serde_json::Error),
    Service(VideoServiceError),
}

impl fmt::Display for VideoRouteInitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => formatter.write_str("video route configuration could not be read"),
            Self::Json(_) => formatter.write_str("video route configuration is invalid"),
            Self::Service(_) => formatter.write_str("video service could not be opened"),
        }
    }
}

impl std::error::Error for VideoRouteInitError {}

impl From<io::Error> for VideoRouteInitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for VideoRouteInitError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<VideoServiceError> for VideoRouteInitError {
    fn from(error: VideoServiceError) -> Self {
        Self::Service(error)
    }
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiskVideoConfig {
    #[serde(default)]
    ffmpeg_program: Option<PathBuf>,
    #[serde(default)]
    ffprobe_program: Option<PathBuf>,
    #[serde(default)]
    max_media_bytes: Option<u64>,
    #[serde(default)]
    command_timeout_ms: Option<u64>,
    #[serde(default, alias = "enableExport")]
    allow_export: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoBatchPatchRequest {
    pub edits: Vec<VideoEdit>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoBatchPatchResponse {
    pub atomic: bool,
    pub applied_edits: usize,
    pub project: VideoProject,
}

#[derive(Debug)]
pub(crate) struct HttpApiError {
    status: StatusCode,
    request_id: Uuid,
    pub(crate) error: ApiError,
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
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn success<T: Serialize>(id: Uuid, data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope {
        request_id: id,
        status: "succeeded".into(),
        data,
    })
}

fn map_core_error(error: CoreError, id: Uuid) -> HttpApiError {
    match error {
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
            "Studio job operation failed",
            false,
        ),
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
        VideoServiceError::IdempotencyConflict => HttpApiError::new(
            StatusCode::CONFLICT,
            id,
            ApiErrorCode::InvalidRequest,
            "The request id was already used for a different video export",
            false,
        ),
        VideoServiceError::InvalidRequest(_) | VideoServiceError::InvalidMedia => {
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
            "FFmpeg could not complete the video operation",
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

fn redact_tts_message(raw: &str, api_key: Option<&str>) -> String {
    let mut sanitized = studio_core::redact::redact_secrets(raw, &[api_key]);
    if let Some(secret) = api_key.map(str::trim).filter(|s| s.chars().count() >= 4) {
        if sanitized.contains(secret) {
            sanitized = sanitized.replace(secret, studio_core::redact::REDACTED);
        }
    }
    sanitized
}

fn map_tts_error(error: TtsError, api_key: Option<&str>, id: Uuid) -> HttpApiError {
    let safe = redact_tts_message(&error.to_string(), api_key);
    match error {
        TtsError::InvalidRequest(_) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            safe,
            false,
        ),
        TtsError::Unavailable(_) => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            safe,
            true,
        ),
        TtsError::Upstream(_) => HttpApiError::new(
            StatusCode::BAD_GATEWAY,
            id,
            ApiErrorCode::UpstreamError,
            safe,
            true,
        ),
        TtsError::Io(_) => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "TTS I/O operation failed",
            false,
        ),
    }
}

/// Opens the video service using Studio data/video.json and optional environment overrides.
/// Supported environment overrides are STUDIO_FFMPEG, STUDIO_FFPROBE, FFMPEG_PATH and FFPROBE_PATH.
pub fn state_from_core(core: Arc<StudioCore>) -> Result<VideoRouteState, VideoRouteInitError> {
    let config_path = core.data_dir().join("video.json");
    let disk = match std::fs::read_to_string(&config_path) {
        Ok(text) => serde_json::from_str::<DiskVideoConfig>(&text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => DiskVideoConfig::default(),
        Err(error) => return Err(error.into()),
    };

    let ffmpeg_program = std::env::var_os("STUDIO_FFMPEG")
        .or_else(|| std::env::var_os("FFMPEG_PATH"))
        .map(PathBuf::from)
        .or(disk.ffmpeg_program);
    let ffprobe_program = std::env::var_os("STUDIO_FFPROBE")
        .or_else(|| std::env::var_os("FFPROBE_PATH"))
        .map(PathBuf::from)
        .or(disk.ffprobe_program);
    let max_media_bytes = disk
        .max_media_bytes
        .unwrap_or(DEFAULT_MAX_MEDIA_BYTES)
        .clamp(1, MAX_HTTP_BODY_BYTES as u64);
    let config = VideoConfig {
        ffmpeg_program,
        ffprobe_program,
        max_media_bytes,
        command_timeout_ms: disk
            .command_timeout_ms
            .unwrap_or(30 * 60 * 1000)
            .clamp(1, 24 * 60 * 60 * 1000),
    };
    let video = VideoService::open_at(core.data_dir().to_path_buf(), config)?;
    Ok(VideoRouteState {
        core,
        video: Arc::new(video),
        export_enabled: disk.allow_export.unwrap_or(false),
        export_override: Arc::new(AtomicU8::new(0)),
        max_media_bytes,
    })
}

/// Video API routes. The returned router has its own state and Core bearer middleware.
#[allow(dead_code)]
pub fn router(core: Arc<StudioCore>) -> Result<Router, VideoRouteInitError> {
    Ok(router_with_state(state_from_core(core)?))
}

pub fn router_with_state(state: VideoRouteState) -> Router {
    Router::new()
        .route(
            "/api/v1/video/projects",
            get(list_projects).post(create_project_ext),
        )
        .route(
            "/api/v1/video/projects/{id}",
            get(get_project).patch(batch_patch).delete(delete_project),
        )
        .route("/api/v1/video/projects/{id}/edits", post(typed_edit))
        .route("/api/v1/video/projects/{id}/undo", post(undo_project))
        .route("/api/v1/video/projects/{id}/redo", post(redo_project))
        .route("/api/v1/video/projects/{id}/clips", post(add_clip))
        .route(
            "/api/v1/video/projects/{id}/clips/from-gallery",
            post(attach_gallery_clip),
        )
        .route(
            "/api/v1/video/projects/{id}/pip/from-gallery",
            post(attach_gallery_pip),
        )
        .route("/api/v1/video/projects/{id}/srt", get(export_project_srt))
        .route(
            "/api/v1/video/projects/{id}/tts-voiceover",
            post(tts_voiceover),
        )
        .route("/api/v1/video/projects/{id}/frame", get(project_frame))
        .route(
            "/api/v1/video/projects/{id}/preview/strip",
            get(project_preview_strip),
        )
        .route("/api/v1/video/projects/{id}/export", post(export_project))
        .route("/api/v1/video/hardware", get(video_hardware))
        .route("/api/v1/video/presets", get(list_director_presets))
        .route("/api/v1/video/tts/voices", post(tts_voices))
        .route("/api/v1/video/tts/synthesize", post(tts_synthesize))
        .route("/api/v1/video/media", post(import_media))
        .route(
            "/api/v1/video/media/{media_id}/wav",
            get(decode_media_wav),
        )
        .route("/api/v1/video/audio", post(import_audio))
        .route("/api/v1/video/config", post(update_video_config))
        .route("/api/v1/video/generate", post(generate_video))
        .route(
            "/api/v1/video/html-animation/templates",
            get(list_html_templates),
        )
        .route(
            "/api/v1/video/html-animation/render",
            post(render_html_animation),
        )
        .layer(DefaultBodyLimit::max(
            state
                .max_media_bytes
                .saturating_add(1024 * 1024)
                .min(MAX_HTTP_BODY_BYTES as u64) as usize,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

/// 本机 Agent 通道同构视频/动画/剪辑路由（不含 `/config`，由 main.rs 挂载 `authorize_agent` 守卫）。
pub fn agent_router_with_state(state: VideoRouteState) -> Router {
    Router::new()
        .route(
            "/api/v1/agent/video/projects",
            get(list_projects).post(create_project_ext),
        )
        .route(
            "/api/v1/agent/video/projects/{id}",
            get(get_project).patch(batch_patch).delete(delete_project),
        )
        .route("/api/v1/agent/video/projects/{id}/edits", post(typed_edit))
        .route("/api/v1/agent/video/projects/{id}/undo", post(undo_project))
        .route("/api/v1/agent/video/projects/{id}/redo", post(redo_project))
        .route("/api/v1/agent/video/projects/{id}/clips", post(add_clip))
        .route(
            "/api/v1/agent/video/projects/{id}/clips/from-gallery",
            post(attach_gallery_clip),
        )
        .route(
            "/api/v1/agent/video/projects/{id}/pip/from-gallery",
            post(attach_gallery_pip),
        )
        .route(
            "/api/v1/agent/video/projects/{id}/srt",
            get(export_project_srt),
        )
        .route(
            "/api/v1/agent/video/projects/{id}/tts-voiceover",
            post(tts_voiceover),
        )
        .route("/api/v1/agent/video/projects/{id}/frame", get(project_frame))
        .route(
            "/api/v1/agent/video/projects/{id}/preview/strip",
            get(project_preview_strip),
        )
        .route(
            "/api/v1/agent/video/projects/{id}/export",
            post(export_project),
        )
        .route("/api/v1/agent/video/hardware", get(video_hardware))
        .route("/api/v1/agent/video/presets", get(list_director_presets))
        .route("/api/v1/agent/video/tts/voices", post(tts_voices))
        .route("/api/v1/agent/video/tts/synthesize", post(tts_synthesize))
        .route(
            "/api/v1/agent/video/media/{media_id}/wav",
            get(decode_media_wav),
        )
        .route("/api/v1/agent/video/generate", post(generate_video))
        .route(
            "/api/v1/agent/video/html-animation/templates",
            get(list_html_templates),
        )
        .route(
            "/api/v1/agent/video/html-animation/render",
            post(render_html_animation),
        )
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(state)
}

async fn authorize(
    State(state): State<VideoRouteState>,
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

async fn list_projects(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<Vec<VideoProject>>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let projects = tokio::task::spawn_blocking(move || video.list_projects())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video project list worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, projects))
}

async fn get_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let project = tokio::task::spawn_blocking(move || video.get_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video project query worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, project))
}

pub(crate) fn validate_canvas_spec(spec: &VideoCanvasSpec) -> Result<(), &'static str> {
    if !(64..=3840).contains(&spec.width)
        || !(64..=3840).contains(&spec.height)
        || spec.width % 2 != 0
        || spec.height % 2 != 0
    {
        return Err("canvas width and height must be even numbers between 64 and 3840");
    }
    if !(10..=60).contains(&spec.fps) {
        return Err("canvas fps must be between 10 and 60");
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProjectCreateExtRequest {
    pub name: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachGalleryClipRequest {
    pub job_id: String,
    pub asset_id: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub ken_burns: Option<KenBurnsMotion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameQuery {
    #[serde(default)]
    at_ms: u64,
    #[serde(default)]
    edge: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewStripQuery {
    #[serde(default)]
    fps: Option<u32>,
    #[serde(default)]
    edge: Option<u32>,
    #[serde(default)]
    max_frames: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateVideoConfigRequest {
    allow_export: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlTemplateListResponse {
    pub templates: Vec<HtmlAnimationTemplate>,
}

async fn create_project_ext(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<VideoProjectCreateExtRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<VideoProject>>), HttpApiError> {
    let id = request_id(&headers);
    let requested_spec = if input.width.is_some() || input.height.is_some() || input.fps.is_some() {
        let defaults = VideoCanvasSpec::default();
        let spec = VideoCanvasSpec {
            width: input.width.unwrap_or(defaults.width),
            height: input.height.unwrap_or(defaults.height),
            fps: input.fps.unwrap_or(defaults.fps),
        };
        if let Err(message) = validate_canvas_spec(&spec) {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                message,
                false,
            ));
        }
        Some(spec)
    } else {
        None
    };
    let video = state.video.clone();
    let name = input.name;
    let project = tokio::task::spawn_blocking(move || {
        let mut project = video.create_project(&name)?;
        if let Some(spec) = requested_spec {
            project = video.edit_project(&project.id, VideoEdit::SetCanvasSpec { spec })?;
        }
        Ok::<_, VideoServiceError>(project)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Video project create worker failed",
            false,
        )
    })?
    .map_err(|error| map_video_error(error, id))?;
    Ok((StatusCode::CREATED, success(id, project)))
}

async fn delete_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let deleted = tokio::task::spawn_blocking(move || video.delete_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video project delete worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, serde_json::json!({ "deleted": deleted })))
}

pub(crate) async fn attach_gallery_clip_inner(
    state: &VideoRouteState,
    project_id: &str,
    input: AttachGalleryClipRequest,
    id: Uuid,
) -> Result<VideoProject, HttpApiError> {
    let job_id = Uuid::parse_str(input.job_id.trim()).map_err(|_| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "jobId must be a valid UUID",
            false,
        )
    })?;
    let asset_id = Uuid::parse_str(input.asset_id.trim()).map_err(|_| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "assetId must be a valid UUID",
            false,
        )
    })?;
    let located = state
        .core
        .image_asset_path(job_id, asset_id)
        .map_err(|error| map_core_error(error, id))?;
    let (path, media_type) = match located {
        Some(found) => found,
        None => {
            if let Ok(Some((vpath, vtype))) = video_asset_for_job(&state.video, job_id, asset_id) {
                (vpath, vtype.to_owned())
            } else {
                return Err(HttpApiError::new(
                    StatusCode::NOT_FOUND,
                    id,
                    ApiErrorCode::JobNotFound,
                    "Gallery asset not found",
                    false,
                ));
            }
        }
    };
    let short_name = format!("作品-{}", &asset_id.to_string()[..8]);
    let video = state.video.clone();
    let project_id_owned = project_id.to_owned();
    let duration_ms = input.duration_ms.unwrap_or(3500).clamp(500, 60_000);
    let ken_burns = input.ken_burns.unwrap_or(KenBurnsMotion::ZoomIn);
    tokio::task::spawn_blocking(move || {
        if media_type.starts_with("video/") {
            let media = video.register_external_video_file(&path, &short_name)?;
            video.add_clip(&project_id_owned, &media.media_id)
        } else {
            let media = video.register_image_asset(&path, &short_name)?;
            video.attach_image_clip(&project_id_owned, &media.media_id, duration_ms, ken_burns)
        }
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Gallery clip attach worker failed",
            false,
        )
    })?
    .map_err(|error| map_video_error(error, id))
}

async fn attach_gallery_clip(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<AttachGalleryClipRequest>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project = attach_gallery_clip_inner(&state, &project_id, input, id).await?;
    Ok(success(id, project))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TtsVoicesRequest {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
}

impl fmt::Debug for TtsVoicesRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TtsVoicesRequest")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoicesResponse {
    pub voices: Vec<TtsVoiceInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSynthesizeResponse {
    pub audio_base64: String,
    pub extension: String,
    pub mime_type: String,
    pub duration_ms: u64,
    pub resolved_voice_id: String,
    pub aligned_overlays: Vec<VideoTextOverlay>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TtsVoiceoverRequest {
    pub provider: TtsProviderKind,
    pub text: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub voice_name: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub speed: Option<f32>,
    #[serde(default)]
    pub stability: Option<f32>,
    #[serde(default)]
    pub similarity_boost: Option<f32>,
    #[serde(default)]
    pub start_ms: Option<u64>,
    #[serde(default)]
    pub volume: Option<f32>,
    #[serde(default)]
    pub attach_subtitles: Option<bool>,
    #[serde(default)]
    pub replace_subtitles: Option<bool>,
    #[serde(default)]
    pub clip_name: Option<String>,
}

impl fmt::Debug for TtsVoiceoverRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TtsVoiceoverRequest")
            .field("provider", &self.provider)
            .field("text_chars", &self.text.chars().count())
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("voice_id", &self.voice_id)
            .field("voice_name", &self.voice_name)
            .field("start_ms", &self.start_ms)
            .field("volume", &self.volume)
            .field("attach_subtitles", &self.attach_subtitles)
            .field("replace_subtitles", &self.replace_subtitles)
            .field("clip_name", &self.clip_name)
            .finish()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoiceoverResponse {
    pub project: VideoProject,
    pub media_id: String,
    pub audio_clip_id: String,
    pub duration_ms: u64,
    pub resolved_voice_id: String,
    pub subtitle_count: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachGalleryPipRequest {
    pub job_id: String,
    pub asset_id: String,
    #[serde(default)]
    pub start_ms: Option<u64>,
    #[serde(default)]
    pub end_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default, alias = "xNorm")]
    pub x: Option<f32>,
    #[serde(default, alias = "yNorm")]
    pub y: Option<f32>,
    #[serde(default)]
    pub scale: Option<f32>,
    #[serde(default)]
    pub opacity: Option<f32>,
    #[serde(default, alias = "name")]
    pub label: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SrtExportQuery {
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SrtExportJsonResponse {
    srt: String,
}

fn clean_display_label(raw: Option<&str>, fallback: String, max_chars: usize) -> String {
    let cleaned = raw
        .map(|s| {
            s.chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
        })
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    if cleaned.is_empty() {
        fallback
    } else {
        cleaned.chars().take(max_chars).collect()
    }
}

async fn run_tts_synthesize(
    req: &TtsSynthesizeRequest,
    ffmpeg_bin: PathBuf,
    id: Uuid,
) -> Result<studio_core::tts_service::TtsSynthesizeResult, HttpApiError> {
    let api_key = req.api_key.clone();
    let res = if matches!(req.provider, TtsProviderKind::WindowsSapi) {
        let req_owned = req.clone();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(studio_core::tts_service::synthesize(
                &req_owned,
                Some(&ffmpeg_bin),
            ))
        })
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "TTS synthesis worker failed",
                false,
            )
        })?
    } else {
        studio_core::tts_service::synthesize(req, Some(&ffmpeg_bin)).await
    };
    res.map_err(|err| map_tts_error(err, api_key.as_deref(), id))
}

async fn tts_voices(
    headers: HeaderMap,
    Json(input): Json<TtsVoicesRequest>,
) -> Result<Json<SuccessEnvelope<TtsVoicesResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let voices = studio_core::tts_service::list_voices(&input.base_url, &input.api_key)
        .await
        .map_err(|err| map_tts_error(err, Some(&input.api_key), id))?;
    Ok(success(id, TtsVoicesResponse { voices }))
}

async fn tts_synthesize(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<TtsSynthesizeRequest>,
) -> Result<Json<SuccessEnvelope<TtsSynthesizeResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let ffmpeg_bin = state.video.ffmpeg_bin_path();
    let synth = run_tts_synthesize(&input, ffmpeg_bin, id).await?;
    Ok(success(
        id,
        TtsSynthesizeResponse {
            audio_base64: crate::midi_routes::base64_encode(&synth.audio_bytes),
            extension: synth.extension,
            mime_type: synth.mime_type,
            duration_ms: synth.duration_ms,
            resolved_voice_id: synth.resolved_voice_id,
            aligned_overlays: synth.aligned_overlays,
        },
    ))
}

pub(crate) async fn tts_voiceover_inner(
    state: &VideoRouteState,
    project_id: &str,
    input: TtsVoiceoverRequest,
    id: Uuid,
) -> Result<TtsVoiceoverResponse, HttpApiError> {
    const MAX_TIMELINE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
    let start_ms = input.start_ms.unwrap_or(0);
    if start_ms > MAX_TIMELINE_MS {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "startMs must be within 7 days",
            false,
        ));
    }
    let volume = input.volume.unwrap_or(1.0);
    if !volume.is_finite() || !(0.0..=2.0).contains(&volume) {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "volume must be finite and between 0.0 and 2.0",
            false,
        ));
    }
    let attach_subtitles = input.attach_subtitles.unwrap_or(true);
    let replace_subtitles = input.replace_subtitles.unwrap_or(false);
    let clip_name_opt = input.clip_name.clone();

    // 先验证目标工程存在，避免无意义消耗外部 TTS 请求。
    let pid_check = project_id.to_owned();
    let video_check = state.video.clone();
    tokio::task::spawn_blocking(move || video_check.get_project(&pid_check))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video project lookup worker failed",
                false,
            )
        })?
        .map_err(|err| map_video_error(err, id))?;

    let tts_req = TtsSynthesizeRequest {
        provider: input.provider,
        text: input.text,
        base_url: input.base_url,
        api_key: input.api_key,
        voice_id: input.voice_id,
        voice_name: input.voice_name,
        model_id: input.model_id,
        speed: input.speed,
        stability: input.stability,
        similarity_boost: input.similarity_boost,
    };
    let ffmpeg_bin = state.video.ffmpeg_bin_path();
    let synth = run_tts_synthesize(&tts_req, ffmpeg_bin, id).await?;

    let video = state.video.clone();
    let project_id_owned = project_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let safe_ext = match synth.extension.as_str() {
            "wav" | "mp3" | "aac" | "m4a" | "ogg" | "flac" => synth.extension.as_str(),
            _ => "mp3",
        };
        let filename = format!(
            "tts-voiceover-{}.{safe_ext}",
            &Uuid::new_v4().to_string()[..8]
        );
        // 优先走完整音频探测落盘；离线测试环境缺少 ffprobe 时降级到 import_media 落盘。
        let media = match video.import_audio_file(&filename, &synth.audio_bytes) {
            Ok(record) => record,
            Err(VideoServiceError::ToolUnavailable) => {
                video.import_media(&filename, io::Cursor::new(synth.audio_bytes.as_slice()))?
            }
            Err(err) => return Err(err),
        };

        let existing = video.get_project(&project_id_owned)?;
        let mut edits = Vec::new();
        if replace_subtitles {
            for ov in existing.overlays {
                edits.push(VideoEdit::RemoveOverlay { overlay_id: ov.id });
            }
        }

        let audio_clip_id = Uuid::new_v4().to_string();
        let source_duration_ms = media.duration_ms.unwrap_or(synth.duration_ms).max(1);
        let fallback_label = clean_display_label(
            Some(&format!("TTS 配音 · {}", synth.resolved_voice_id)),
            "TTS 配音".to_owned(),
            180,
        );
        let clip_name = clean_display_label(clip_name_opt.as_deref(), fallback_label, 180);

        edits.push(VideoEdit::AddAudio {
            audio: VideoAudioClip {
                id: audio_clip_id.clone(),
                media_id: media.media_id.clone(),
                name: clip_name,
                source_duration_ms,
                start_ms,
                in_ms: 0,
                out_ms: source_duration_ms,
                volume,
                fade_in_ms: 0,
                fade_out_ms: 0,
            },
        });

        let mut subtitle_count = 0usize;
        if attach_subtitles {
            for mut ov in synth.aligned_overlays {
                ov.id = Uuid::new_v4().to_string();
                ov.start_ms = ov.start_ms.saturating_add(start_ms);
                ov.end_ms = ov
                    .end_ms
                    .saturating_add(start_ms)
                    .max(ov.start_ms.saturating_add(1));
                edits.push(VideoEdit::AddOverlay { overlay: ov });
                subtitle_count += 1;
            }
        }

        let project = video.apply_edits(&project_id_owned, edits)?;
        Ok::<_, VideoServiceError>(TtsVoiceoverResponse {
            project,
            media_id: media.media_id,
            audio_clip_id,
            duration_ms: source_duration_ms,
            resolved_voice_id: synth.resolved_voice_id,
            subtitle_count,
        })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "TTS voiceover apply worker failed",
            false,
        )
    })?
    .map_err(|err| map_video_error(err, id))
}

async fn tts_voiceover(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<TtsVoiceoverRequest>,
) -> Result<Json<SuccessEnvelope<TtsVoiceoverResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let outcome = tts_voiceover_inner(&state, &project_id, input, id).await?;
    Ok(success(id, outcome))
}

pub(crate) async fn attach_gallery_pip_inner(
    state: &VideoRouteState,
    project_id: &str,
    input: AttachGalleryPipRequest,
    id: Uuid,
) -> Result<VideoProject, HttpApiError> {
    const MAX_TIMELINE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
    let job_id = Uuid::parse_str(input.job_id.trim()).map_err(|_| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "jobId must be a valid UUID",
            false,
        )
    })?;
    let asset_id = Uuid::parse_str(input.asset_id.trim()).map_err(|_| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "assetId must be a valid UUID",
            false,
        )
    })?;
    let start_ms = input.start_ms.unwrap_or(0);
    let duration_ms = match input.end_ms {
        Some(end_ms) => {
            if end_ms <= start_ms {
                return Err(HttpApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    id,
                    ApiErrorCode::InvalidRequest,
                    "endMs must be greater than startMs",
                    false,
                ));
            }
            end_ms - start_ms
        }
        None => input.duration_ms.unwrap_or(4000),
    };
    if start_ms > MAX_TIMELINE_MS
        || duration_ms == 0
        || start_ms.saturating_add(duration_ms) > MAX_TIMELINE_MS
    {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "PiP startMs/endMs must be valid within 7 days",
            false,
        ));
    }
    let x = input.x.unwrap_or(0.68);
    let y = input.y.unwrap_or(0.08);
    let scale = input.scale.unwrap_or(0.28);
    let opacity = input.opacity.unwrap_or(1.0);
    if !x.is_finite() || !(0.0..=1.0).contains(&x) || !y.is_finite() || !(0.0..=1.0).contains(&y)
    {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "x and y must be finite and within 0.0..=1.0",
            false,
        ));
    }
    if !scale.is_finite() || !(0.05..=2.0).contains(&scale) {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "scale must be finite and between 0.05 and 2.0",
            false,
        ));
    }
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "opacity must be finite and between 0.0 and 1.0",
            false,
        ));
    }

    let located = state
        .core
        .image_asset_path(job_id, asset_id)
        .map_err(|error| map_core_error(error, id))?;
    let Some((path, media_type)) = located else {
        return Err(HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "Gallery image asset not found",
            false,
        ));
    };
    if !media_type.starts_with("image/") {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "Only gallery image assets can be attached as PiP",
            false,
        ));
    }

    let fallback_label = format!("画中画-{}", &asset_id.to_string()[..8]);
    let label = clean_display_label(input.label.as_deref(), fallback_label, 180);
    let video = state.video.clone();
    let project_id_owned = project_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let media = video.register_image_asset(&path, &label)?;
        let pip = VideoPipClip {
            id: Uuid::new_v4().to_string(),
            name: label,
            media_id: media.media_id,
            start_ms,
            duration_ms,
            x_norm: x,
            y_norm: y,
            scale,
            opacity,
            keyframes: Vec::new(),
        };
        video.edit_project(&project_id_owned, VideoEdit::AddPip { pip })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Gallery PiP attach worker failed",
            false,
        )
    })?
    .map_err(|error| map_video_error(error, id))
}

async fn attach_gallery_pip(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<AttachGalleryPipRequest>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let project = attach_gallery_pip_inner(&state, &project_id, input, id).await?;
    Ok(success(id, project))
}

async fn export_project_srt(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Query(query): Query<SrtExportQuery>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let as_json = match query.format.as_deref().map(str::trim) {
        None | Some("") => false,
        Some(f) if f.eq_ignore_ascii_case("json") => true,
        Some(f) if f.eq_ignore_ascii_case("srt") || f.eq_ignore_ascii_case("text") => false,
        Some(_) => {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "format must be 'srt' or 'json'",
                false,
            ));
        }
    };
    let video = state.video.clone();
    let project = tokio::task::spawn_blocking(move || video.get_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video project SRT export worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    let srt = studio_core::video_service::export_overlays_to_srt(&project.overlays);
    if as_json {
        return Ok(success(id, SrtExportJsonResponse { srt }).into_response());
    }
    let mut response = Response::new(Body::from(srt));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn decode_media_wav(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(media_id): Path<String>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let media_uuid = Uuid::parse_str(media_id.trim()).map_err(|_| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "mediaId must be a valid UUID",
            false,
        )
    })?;
    let video = state.video.clone();
    let bytes = tokio::task::spawn_blocking(move || video.decode_audio_media_to_wav(media_uuid))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Audio WAV decode worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    let content_length = bytes.len().to_string();
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    if let Ok(value) = HeaderValue::from_str(&content_length) {
        response.headers_mut().insert(header::CONTENT_LENGTH, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn project_frame(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Query(query): Query<FrameQuery>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let edge = query.edge.unwrap_or(720).clamp(160, 1280);
    let at_ms = query.at_ms;
    let video = state.video.clone();
    let bytes = tokio::task::spawn_blocking(move || video.extract_project_frame(&project_id, at_ms, edge))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Frame extraction worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn project_preview_strip(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Query(query): Query<PreviewStripQuery>,
) -> Result<Json<SuccessEnvelope<ProjectPreviewStrip>>, HttpApiError> {
    let id = request_id(&headers);
    let fps = query.fps.unwrap_or(12);
    let edge = query.edge.unwrap_or(480);
    let max_frames = query.max_frames.unwrap_or(180);
    let video = state.video.clone();
    let strip = tokio::task::spawn_blocking(move || {
        video.extract_project_preview_strip(&project_id, fps, edge, max_frames)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Preview strip extraction worker failed",
            false,
        )
    })?
    .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, strip))
}

async fn video_hardware(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<VideoHardwareInfo>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let info = tokio::task::spawn_blocking(move || video.hardware_info())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video hardware probe worker failed",
                false,
            )
        })?;
    Ok(success(id, info))
}

async fn list_director_presets(headers: HeaderMap) -> Json<SuccessEnvelope<serde_json::Value>> {
    let id = request_id(&headers);
    success(
        id,
        serde_json::json!({
            "presets": studio_core::video_presets::builtin_director_presets(),
        }),
    )
}

async fn import_audio(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<SuccessEnvelope<VideoMediaRef>>), HttpApiError> {
    let id = request_id(&headers);
    let mut filename = None;
    let mut bytes = Vec::new();
    while let Some(mut field) = multipart.next_field().await.map_err(|_| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "Malformed audio multipart request",
            false,
        )
    })? {
        let name = field.name().unwrap_or_default();
        if name != "file" && name != "audio" && name != "media" {
            continue;
        }
        filename = field.file_name().map(str::to_owned);
        while let Some(chunk) = field.chunk().await.map_err(|_| {
            HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "Malformed audio upload stream",
                false,
            )
        })? {
            if (bytes.len() + chunk.len()) as u64 > state.max_media_bytes {
                return Err(HttpApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    id,
                    ApiErrorCode::InvalidRequest,
                    "Audio file exceeds configured byte limit",
                    false,
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        break;
    }
    let Some(filename) = filename else {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "Audio filename is required",
            false,
        ));
    };
    let video = state.video.clone();
    let media = tokio::task::spawn_blocking(move || video.import_audio_file(&filename, &bytes))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Audio import worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok((StatusCode::CREATED, success(id, media)))
}

async fn update_video_config(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<UpdateVideoConfigRequest>,
) -> Result<Json<SuccessEnvelope<serde_json::Value>>, HttpApiError> {
    let id = request_id(&headers);
    state.set_export_enabled(input.allow_export).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Failed to persist video.json",
            false,
        )
    })?;
    Ok(success(
        id,
        serde_json::json!({
            "allowExport": state.is_export_enabled(),
            "capability": state.capability_status(),
        }),
    ))
}

pub(crate) fn enqueue_and_spawn_video_generate(
    state: &VideoRouteState,
    input: &VideoGenerateRequest,
    id: Uuid,
) -> Result<(JobReceipt, bool), HttpApiError> {
    let (receipt, created) = state
        .core
        .enqueue_video_generate_job(id, input)
        .map_err(|error| match error {
            CoreError::InvalidProfile(msg) => HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                msg,
                false,
            ),
            other => map_core_error(other, id),
        })?;
    if created {
        let core = state.core.clone();
        let video = state.video.clone();
        let job_id = receipt.job_id;
        tokio::spawn(async move {
            if let Err(error) = core.run_video_generate_job(job_id, Some(&video)).await {
                tracing::error!(job_id = %job_id, error = %error, "cloud video generate job failed");
                let _ = core.fail_image_job(job_id, &error);
            }
        });
    }
    Ok((receipt, created))
}

async fn generate_video(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<VideoGenerateRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    let id = request_id(&headers);
    let (receipt, _) = enqueue_and_spawn_video_generate(&state, &input, id)?;
    Ok((StatusCode::ACCEPTED, success(id, receipt)))
}

async fn list_html_templates(
    headers: HeaderMap,
) -> Json<SuccessEnvelope<HtmlTemplateListResponse>> {
    let id = request_id(&headers);
    success(
        id,
        HtmlTemplateListResponse {
            templates: studio_core::html_anim_service::builtin_templates(),
        },
    )
}

pub(crate) fn enqueue_and_spawn_html_anim(
    state: &VideoRouteState,
    input: &HtmlAnimationRenderRequest,
    id: Uuid,
) -> Result<(JobReceipt, bool), HttpApiError> {
    let (receipt, created) = state
        .core
        .enqueue_html_animation_job(id, input)
        .map_err(|error| match error {
            CoreError::InvalidProfile(msg) => HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                msg,
                false,
            ),
            other => map_core_error(other, id),
        })?;
    if created {
        let core = state.core.clone();
        let video = state.video.clone();
        let job_id = receipt.job_id;
        tokio::spawn(async move {
            let core_for_err = core.clone();
            match tokio::task::spawn_blocking(move || {
                core.run_html_animation_job_blocking(job_id, Some(&video))
            })
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    tracing::error!(job_id = %job_id, error = %error, "html anim render job failed");
                    let _ = core_for_err.fail_image_job(job_id, &error);
                }
                Err(error) => {
                    tracing::error!(job_id = %job_id, error = %error, "html anim render worker panicked");
                }
            }
        });
    }
    Ok((receipt, created))
}

async fn render_html_animation(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<HtmlAnimationRenderRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    let id = request_id(&headers);
    let (receipt, _) = enqueue_and_spawn_html_anim(&state, &input, id)?;
    Ok((StatusCode::ACCEPTED, success(id, receipt)))
}

pub(crate) fn enqueue_and_spawn_export(
    state: &VideoRouteState,
    project_id: &str,
    format: &str,
    id: Uuid,
) -> Result<JobReceipt, HttpApiError> {
    if !state.is_export_enabled() {
        return Err(HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "Video export is disabled; set allowExport=true in Studio data/video.json or enable via /api/v1/video/config",
            false,
        ));
    }
    let (receipt, created) = state
        .video
        .enqueue_export(id, project_id, format)
        .map_err(|error| map_video_error(error, id))?;
    if created {
        let video = state.video.clone();
        let job_id = receipt.job_id;
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || video.run_export_job(job_id)).await {
                Err(error) => {
                    tracing::error!(job_id = %job_id, error = %error, "video export worker join failed")
                }
                Ok(Err(error)) => {
                    tracing::error!(job_id = %job_id, error = %error, "video export worker failed")
                }
                Ok(Ok(_receipt)) => {}
            }
        });
    }
    Ok(receipt)
}

#[allow(dead_code)]
async fn create_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Json(input): Json<VideoProjectCreateRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<VideoProject>>), HttpApiError> {
    let id = request_id(&headers);
    state
        .video
        .create_project(&input.name)
        .map(|value| (StatusCode::CREATED, success(id, value)))
        .map_err(|error| map_video_error(error, id))
}

/// PATCH is sequential and non-atomic. Clients must serialize writes per project, stop after the first error, then refetch before retrying.
async fn batch_patch(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<VideoBatchPatchRequest>,
) -> Result<Json<SuccessEnvelope<VideoBatchPatchResponse>>, HttpApiError> {
    let id = request_id(&headers);
    if input.edits.is_empty() || input.edits.len() > MAX_BATCH_EDITS {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "edits must contain 1 to 256 typed edits",
            false,
        ));
    }
    let video = state.video.clone();
    let edits = input.edits;
    let outcome = tokio::task::spawn_blocking(move || {
        let mut project = video.get_project(&project_id).map_err(|error| map_video_error(error, id))?;
        let mut applied = 0usize;
        for (index, edit) in edits.into_iter().enumerate() {
            match video.edit_project(&project_id, edit) {
                Ok(value) => {
                    project = value;
                    applied += 1;
                }
                Err(error) => {
                    let mut mapped = map_video_error(error, id);
                    mapped.error.message = format!(
                        "non-atomic batch PATCH failed at edit {index} after {applied} applied edits; refetch the project before retrying"
                    );
                    return Err(mapped);
                }
            }
        }
        Ok(VideoBatchPatchResponse {
            atomic: false,
            applied_edits: applied,
            project,
        })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Video batch patch worker failed",
            false,
        )
    })??;
    Ok(success(id, outcome))
}

/// Single typed edit endpoint. Clients should serialize edits per project and refetch after any error; the service has no batch transaction or optimistic revision check.
async fn typed_edit(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(edit): Json<VideoEdit>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let project = tokio::task::spawn_blocking(move || video.edit_project(&project_id, edit))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video edit worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, project))
}

async fn undo_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let project = tokio::task::spawn_blocking(move || video.undo_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video undo worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, project))
}

async fn redo_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let project = tokio::task::spawn_blocking(move || video.redo_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video redo worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, project))
}

async fn add_clip(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<AddVideoClipRequest>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    let video = state.video.clone();
    let media_id = input.media_id;
    let project = tokio::task::spawn_blocking(move || video.add_clip(&project_id, &media_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video add clip worker failed",
                false,
            )
        })?
        .map_err(|error| map_video_error(error, id))?;
    Ok(success(id, project))
}

async fn export_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<VideoExportRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    let id = request_id(&headers);
    let receipt = enqueue_and_spawn_export(&state, &project_id, &input.format, id)?;
    Ok((StatusCode::ACCEPTED, success(id, receipt)))
}

async fn import_media(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<SuccessEnvelope<VideoMediaRef>>), HttpApiError> {
    let id = request_id(&headers);
    let mut imported: Option<VideoMediaRef> = None;
    while let Some(mut field) = multipart.next_field().await.map_err(|_| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "Malformed video multipart request",
            false,
        )
    })? {
        let field_name = field.name().unwrap_or_default().to_owned();
        if field_name != "file" && field_name != "media" {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "Multipart video field must be file or media",
                false,
            ));
        }
        if imported.is_some() {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "Only one video file may be imported per request",
                false,
            ));
        }
        let filename = field
            .file_name()
            .ok_or_else(|| {
                HttpApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    id,
                    ApiErrorCode::InvalidRequest,
                    "Video filename is required",
                    false,
                )
            })?
            .to_owned();
        let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(4);
        let video = state.video.clone();
        let import_task = tokio::task::spawn_blocking(move || {
            video.import_media(
                &filename,
                MultipartReader {
                    receiver: rx,
                    current: Bytes::new(),
                },
            )
        });
        let mut seen = 0u64;
        let mut too_large = false;
        let mut stream_error = false;
        loop {
            let chunk = match field.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    stream_error = true;
                    let _ = tx
                        .send(Err(io::Error::new(
                            io::ErrorKind::Other,
                            "malformed video upload stream",
                        )))
                        .await;
                    break;
                }
            };
            seen = seen.saturating_add(chunk.len() as u64);
            if seen > state.max_media_bytes {
                too_large = true;
                let _ = tx
                    .send(Err(io::Error::new(
                        io::ErrorKind::Other,
                        "video upload exceeds configured byte limit",
                    )))
                    .await;
                break;
            }
            if tx.send(Ok(chunk)).await.is_err() {
                stream_error = true;
                break;
            }
        }
        drop(tx);
        let result = import_task.await.map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Video import worker failed",
                false,
            )
        })?;
        if too_large {
            return Err(HttpApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                id,
                ApiErrorCode::InvalidRequest,
                "Video upload exceeds the configured byte limit",
                false,
            ));
        }
        if stream_error {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "Video upload stream was closed",
                false,
            ));
        }
        imported = Some(result.map_err(|error| map_video_error(error, id))?);
    }
    let media = imported.ok_or_else(|| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "A video file field is required",
            false,
        )
    })?;
    Ok((StatusCode::CREATED, success(id, media)))
}

/// Call after StudioCore::get_job returns None from main's existing generic job handler.
pub fn video_job_receipt(
    video: &VideoService,
    job_id: Uuid,
) -> Result<Option<JobReceipt>, VideoServiceError> {
    video.get_export_job(job_id)
}

/// Call after StudioCore::image_asset_path returns None. Requires the asset id to appear in the export receipt.
pub fn video_asset_for_job(
    video: &VideoService,
    job_id: Uuid,
    asset_id: Uuid,
) -> Result<Option<(PathBuf, String)>, VideoServiceError> {
    let Some(receipt) = video.get_export_job(job_id)? else {
        return Ok(None);
    };
    if !receipt
        .artifacts
        .iter()
        .any(|artifact| artifact.asset_id == asset_id.to_string())
    {
        return Ok(None);
    }
    video.video_asset_path(asset_id)
}

/// 解析单个 HTTP `Range` 请求头（RFC 9110 §14.1.2）。
/// 支持 `bytes=start-end`、`bytes=start-`、后缀 `bytes=-suffix`；
/// 拒绝多段逗号范围、空文件、非 `bytes=` 单位、非数字、倒挂或越界范围。
pub(crate) fn parse_http_byte_range(raw: &str, total: u64) -> Result<(u64, u64), ()> {
    if total == 0 {
        return Err(());
    }
    let trimmed = raw.trim();
    if trimmed.len() < 6 || !trimmed.as_bytes()[..6].eq_ignore_ascii_case(b"bytes=") {
        return Err(());
    }
    let spec = trimmed[6..].trim();
    if spec.is_empty() || spec.contains(',') {
        return Err(());
    }
    let (start_s, end_s) = spec.split_once('-').ok_or(())?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if start_s.is_empty() {
        if !is_digits(end_s) {
            return Err(());
        }
        let suffix: u64 = end_s.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        let start = total.saturating_sub(suffix);
        return Ok((start, total - 1));
    }
    if !is_digits(start_s) {
        return Err(());
    }
    let start: u64 = start_s.parse().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }
    if end_s.is_empty() {
        return Ok((start, total - 1));
    }
    if !is_digits(end_s) {
        return Err(());
    }
    let raw_end: u64 = end_s.parse().map_err(|_| ())?;
    if raw_end < start {
        return Err(());
    }
    let end = raw_end.min(total - 1);
    Ok((start, end))
}

enum PreparedAssetStream {
    Full {
        file: File,
        total: u64,
    },
    Partial {
        file: File,
        start: u64,
        end: u64,
        total: u64,
    },
    Unsatisfiable {
        total: u64,
    },
}

/// Main's existing asset route can return this response after its Core image lookup misses.
pub async fn video_asset_download_response(
    video: &VideoService,
    job_id: Uuid,
    asset_id: Uuid,
    range_header: Option<&str>,
    request_id: Uuid,
) -> Response {
    let asset = match video_asset_for_job(video, job_id, asset_id) {
        Ok(Some(asset)) => asset,
        Ok(None) => {
            return HttpApiError::new(
                StatusCode::NOT_FOUND,
                request_id,
                ApiErrorCode::JobNotFound,
                "Asset not found for this job",
                false,
            )
            .into_response();
        }
        Err(error) => return map_video_error(error, request_id).into_response(),
    };
    stream_file_response(asset.0, asset.1, range_header, request_id).await
}

/// 统一的流式文件下载响应（支持 HTTP `Range` 206 / 416 分块流式输出，供视频与 Core 资产共用）。
pub(crate) async fn stream_file_response(
    path: PathBuf,
    media_type: String,
    range_header: Option<&str>,
    id: Uuid,
) -> Response {
    match stream_asset(path, media_type, range_header, id).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

pub(crate) async fn stream_asset(
    path: PathBuf,
    media_type: String,
    range_header: Option<&str>,
    id: Uuid,
) -> Result<Response, HttpApiError> {
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Asset media type is invalid",
            false,
        )
    })?;
    let range_owned = range_header.map(str::to_owned);
    let prepared = tokio::task::spawn_blocking(move || {
        let mut file = File::open(&path).map_err(|_| {
            HttpApiError::new(
                StatusCode::NOT_FOUND,
                id,
                ApiErrorCode::JobNotFound,
                "Asset not found",
                false,
            )
        })?;
        let metadata = file.metadata().map_err(|_| {
            HttpApiError::new(
                StatusCode::NOT_FOUND,
                id,
                ApiErrorCode::JobNotFound,
                "Asset not found",
                false,
            )
        })?;
        if !metadata.is_file() {
            return Err(HttpApiError::new(
                StatusCode::NOT_FOUND,
                id,
                ApiErrorCode::JobNotFound,
                "Asset not found",
                false,
            ));
        }
        let total = metadata.len();
        if let Some(raw_range) = range_owned.as_deref() {
            match parse_http_byte_range(raw_range, total) {
                Ok((start, end)) => {
                    if start > 0 {
                        file.seek(SeekFrom::Start(start)).map_err(|_| {
                            HttpApiError::new(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                id,
                                ApiErrorCode::InternalError,
                                "Asset seek failed",
                                false,
                            )
                        })?;
                    }
                    Ok(PreparedAssetStream::Partial {
                        file,
                        start,
                        end,
                        total,
                    })
                }
                Err(()) => Ok(PreparedAssetStream::Unsatisfiable { total }),
            }
        } else {
            Ok(PreparedAssetStream::Full { file, total })
        }
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Asset open worker failed",
            false,
        )
    })??;

    let (file, status, len, content_range_header) = match prepared {
        PreparedAssetStream::Unsatisfiable { total } => {
            let content_range = HeaderValue::from_str(&format!("bytes */{total}")).map_err(|_| {
                HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    "Asset size is invalid",
                    false,
                )
            })?;
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            response
                .headers_mut()
                .insert(header::CONTENT_RANGE, content_range);
            response
                .headers_mut()
                .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Ok(response);
        }
        PreparedAssetStream::Full { file, total } => (file, StatusCode::OK, total, None),
        PreparedAssetStream::Partial {
            file,
            start,
            end,
            total,
        } => {
            let len = end - start + 1;
            let content_range = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
                .map_err(|_| {
                    HttpApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        id,
                        ApiErrorCode::InternalError,
                        "Asset range is invalid",
                        false,
                    )
                })?;
            (file, StatusCode::PARTIAL_CONTENT, len, Some(content_range))
        }
    };

    let content_length = HeaderValue::from_str(&len.to_string()).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Asset size is invalid",
            false,
        )
    })?;
    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(4);
    tokio::task::spawn_blocking(move || {
        let mut reader = file.take(len);
        let mut buffer = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if tx
                        .blocking_send(Ok(Bytes::copy_from_slice(&buffer[..read])))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) => {
                    let _ = tx.blocking_send(Err(error));
                    break;
                }
            }
        }
    });
    let mut response = Response::new(Body::from_stream(stream::unfold(
        rx,
        |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
    )));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, content_length);
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(content_range) = content_range_header {
        response
            .headers_mut()
            .insert(header::CONTENT_RANGE, content_range);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

struct MultipartReader {
    receiver: mpsc::Receiver<Result<Bytes, io::Error>>,
    current: Bytes,
}

impl Read for MultipartReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.current.is_empty() {
                let count = buffer.len().min(self.current.len());
                buffer[..count].copy_from_slice(&self.current[..count]);
                self.current = self.current.slice(count..);
                return Ok(count);
            }
            match self.receiver.blocking_recv() {
                Some(Ok(chunk)) => self.current = chunk,
                Some(Err(error)) => return Err(error),
                None => return Ok(0),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    async fn send_json_request(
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
        let content_type = if body.is_empty() {
            ""
        } else {
            "Content-Type: application/json\r\n"
        };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

    fn parse_json_body(response: &str) -> serde_json::Value {
        let body = response.split("\r\n\r\n").nth(1).unwrap_or_default();
        let start = body.find(['{', '[']).unwrap_or(0);
        let end = body.rfind(['}', ']']).map(|i| i + 1).unwrap_or(body.len());
        serde_json::from_str(&body[start..end]).unwrap()
    }

    #[tokio::test]
    async fn video_undo_and_redo_routes_work_on_bearer_and_agent_channels() {
        let dir = std::env::temp_dir().join(format!("studio-video-routes-undo-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "test-api-token", "test-admin-token")
                .unwrap(),
        );
        let state = state_from_core(core.clone()).unwrap();
        let app = router_with_state(state.clone()).merge(agent_router_with_state(state));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // 1. 常规路由必须鉴权
        let (status, _) =
            send_json_request(address, "POST", "/api/v1/video/projects/missing/undo", None, "")
                .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());
        let (status, _) =
            send_json_request(address, "POST", "/api/v1/video/projects/missing/redo", None, "")
                .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED.as_u16());

        // 2. 不存在的工程在双通道均映射为 404 + job_not_found
        let (status, body) = send_json_request(
            address,
            "POST",
            "/api/v1/video/projects/missing-project/undo",
            Some("test-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND.as_u16());
        assert_eq!(parse_json_body(&body)["error"]["code"], "job_not_found");

        let (status, body) = send_json_request(
            address,
            "POST",
            "/api/v1/agent/video/projects/missing-project/redo",
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND.as_u16());
        assert_eq!(parse_json_body(&body)["error"]["code"], "job_not_found");

        // 3. 创建工程并执行一次编辑（修改画幅规格）
        let (status, created_resp) = send_json_request(
            address,
            "POST",
            "/api/v1/video/projects",
            Some("test-api-token"),
            r#"{"name":"undo-redo-demo"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED.as_u16());
        let created_json = parse_json_body(&created_resp);
        assert_eq!(created_json["status"], "succeeded");
        let pid = created_json["data"]["id"].as_str().unwrap().to_owned();
        let initial_width = created_json["data"]["canvas"]["width"].as_u64().unwrap();
        let initial_height = created_json["data"]["canvas"]["height"].as_u64().unwrap();
        let initial_fps = created_json["data"]["canvas"]["fps"].as_u64().unwrap();
        assert_eq!(created_json["data"]["canUndo"], false);
        assert_eq!(created_json["data"]["canRedo"], false);
        assert_eq!(created_json["data"]["undoCount"], 0);
        assert_eq!(created_json["data"]["redoCount"], 0);

        let edit_body = serde_json::json!({
            "operation": "set_canvas_spec",
            "spec": { "width": 1080, "height": 1920, "fps": 60 }
        })
        .to_string();
        let (status, edited_resp) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/video/projects/{pid}/edits"),
            Some("test-api-token"),
            &edit_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let edited_json = parse_json_body(&edited_resp);
        assert_eq!(edited_json["data"]["canvas"]["width"], 1080);
        assert_eq!(edited_json["data"]["canvas"]["height"], 1920);
        assert_eq!(edited_json["data"]["canvas"]["fps"], 60);
        assert_eq!(edited_json["data"]["canUndo"], true);
        assert_eq!(edited_json["data"]["canRedo"], false);
        assert_eq!(edited_json["data"]["undoCount"], 1);
        assert_eq!(edited_json["data"]["redoCount"], 0);

        // 4. 常规 Bearer 通道调用 undo -> 恢复初始画幅，redo 栈为 1
        let (status, undo_resp) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/video/projects/{pid}/undo"),
            Some("test-api-token"),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let undo_json = parse_json_body(&undo_resp);
        assert_eq!(undo_json["status"], "succeeded");
        assert_eq!(undo_json["data"]["canvas"]["width"], initial_width);
        assert_eq!(undo_json["data"]["canvas"]["height"], initial_height);
        assert_eq!(undo_json["data"]["canvas"]["fps"], initial_fps);
        assert_eq!(undo_json["data"]["canUndo"], false);
        assert_eq!(undo_json["data"]["canRedo"], true);
        assert_eq!(undo_json["data"]["undoCount"], 0);
        assert_eq!(undo_json["data"]["redoCount"], 1);

        // 5. Agent 通道调用 redo -> 恢复 1080x1920@60，undo 栈回 1
        let (status, redo_resp) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/redo"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());
        let redo_json = parse_json_body(&redo_resp);
        assert_eq!(redo_json["status"], "succeeded");
        assert_eq!(redo_json["data"]["canvas"]["width"], 1080);
        assert_eq!(redo_json["data"]["canvas"]["height"], 1920);
        assert_eq!(redo_json["data"]["canvas"]["fps"], 60);
        assert_eq!(redo_json["data"]["canUndo"], true);
        assert_eq!(redo_json["data"]["canRedo"], false);
        assert_eq!(redo_json["data"]["undoCount"], 1);
        assert_eq!(redo_json["data"]["redoCount"], 0);

        // 6. 空栈 redo 返回 422 invalid_request
        let (empty_redo_status, empty_redo_body) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/redo"),
            None,
            "",
        )
        .await;
        assert_eq!(empty_redo_status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());
        assert_eq!(parse_json_body(&empty_redo_body)["error"]["code"], "invalid_request");

        // 7. Agent 通道再 undo 一次，随后空栈再次 undo -> 返回 422 invalid_request
        let (status, _) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/agent/video/projects/{pid}/undo"),
            None,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK.as_u16());

        let (empty_undo_status, empty_undo_body) = send_json_request(
            address,
            "POST",
            &format!("/api/v1/video/projects/{pid}/undo"),
            Some("test-api-token"),
            "",
        )
        .await;
        assert_eq!(empty_undo_status, StatusCode::UNPROCESSABLE_ENTITY.as_u16());
        assert_eq!(parse_json_body(&empty_undo_body)["error"]["code"], "invalid_request");

        server.abort();
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
