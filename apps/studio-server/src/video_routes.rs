use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Multipart, Path, Request, State},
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
    io::{self, Read},
    path::PathBuf,
    sync::Arc,
};
use studio_api::{ApiError, ApiErrorCode, CapabilityStatus, ErrorEnvelope, JobReceipt, SuccessEnvelope};
pub use studio_core::video_service::{
    AddVideoClipRequest, VideoConfig, VideoEdit, VideoExportRequest, VideoMediaRef, VideoProject,
    VideoProjectCreateRequest, VideoService, VideoServiceError,
};
use studio_core::{CoreError, StudioCore};
use tokio::sync::mpsc;
use uuid::Uuid;

const DEFAULT_MAX_MEDIA_BYTES: u64 = 50 * 1024 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 512 * 1024 * 1024;
const FILE_STREAM_CHUNK_BYTES: usize = 256 * 1024;
const MAX_BATCH_EDITS: usize = 256;

/// Route-owned configuration. Export is deliberately disabled unless enabled in video.json.
#[derive(Clone)]
pub struct VideoRouteState {
    pub core: Arc<StudioCore>,
    pub video: Arc<VideoService>,
    pub export_enabled: bool,
    pub max_media_bytes: u64,
}

impl VideoRouteState {
    pub fn capability_status(&self) -> CapabilityStatus {
        CapabilityStatus {
            configured: true,
            available: Some(self.export_enabled),
            reason: Some(if self.export_enabled {
                "Video service is ready; export is enabled".into()
            } else {
                "Video service is ready; export is disabled by allowExport".into()
            }),
            observed_at: None,
        }
    }
}

#[derive(Debug)]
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
        max_media_bytes,
    })
}

/// Video API routes. The returned router has its own state and Core bearer middleware.
pub fn router(core: Arc<StudioCore>) -> Result<Router, VideoRouteInitError> {
    Ok(router_with_state(state_from_core(core)?))
}

pub fn router_with_state(state: VideoRouteState) -> Router {
    Router::new()
        .route(
            "/api/v1/video/projects",
            get(list_projects).post(create_project),
        )
        .route(
            "/api/v1/video/projects/{id}",
            get(get_project).patch(batch_patch),
        )
        .route("/api/v1/video/projects/{id}/edits", post(typed_edit))
        .route("/api/v1/video/projects/{id}/clips", post(add_clip))
        .route("/api/v1/video/projects/{id}/export", post(export_project))
        .route("/api/v1/video/media", post(import_media))
        .layer(DefaultBodyLimit::max(
            state
                .max_media_bytes
                .saturating_add(1024 * 1024)
                .min(MAX_HTTP_BODY_BYTES as u64) as usize,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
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
    state
        .video
        .list_projects()
        .map(|value| success(id, value))
        .map_err(|error| map_video_error(error, id))
}

async fn get_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .video
        .get_project(&project_id)
        .map(|value| success(id, value))
        .map_err(|error| map_video_error(error, id))
}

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
    let mut project = state
        .video
        .get_project(&project_id)
        .map_err(|error| map_video_error(error, id))?;
    let mut applied = 0usize;
    for (index, edit) in input.edits.into_iter().enumerate() {
        match state.video.edit_project(&project_id, edit) {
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
    Ok(success(
        id,
        VideoBatchPatchResponse {
            atomic: false,
            applied_edits: applied,
            project,
        },
    ))
}

/// Single typed edit endpoint. Clients should serialize edits per project and refetch after any error; the service has no batch transaction or optimistic revision check.
async fn typed_edit(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(edit): Json<VideoEdit>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .video
        .edit_project(&project_id, edit)
        .map(|value| success(id, value))
        .map_err(|error| map_video_error(error, id))
}

async fn add_clip(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<AddVideoClipRequest>,
) -> Result<Json<SuccessEnvelope<VideoProject>>, HttpApiError> {
    let id = request_id(&headers);
    state
        .video
        .add_clip(&project_id, &input.media_id)
        .map(|value| success(id, value))
        .map_err(|error| map_video_error(error, id))
}

async fn export_project(
    State(state): State<VideoRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(input): Json<VideoExportRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<JobReceipt>>), HttpApiError> {
    let id = request_id(&headers);
    if !state.export_enabled {
        return Err(HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "Video export is disabled; set allowExport=true in Studio data/video.json",
            false,
        ));
    }
    let (receipt, created) = state
        .video
        .enqueue_export(id, &project_id, &input.format)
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

/// Main's existing asset route can return this response after its Core image lookup misses.
pub async fn video_asset_download_response(
    video: &VideoService,
    job_id: Uuid,
    asset_id: Uuid,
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
    match stream_asset(asset.0, asset.1, request_id).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn stream_asset(
    path: PathBuf,
    media_type: String,
    id: Uuid,
) -> Result<Response, HttpApiError> {
    let file = File::open(&path).map_err(|_| {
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
    let content_type = HeaderValue::from_str(&media_type).map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Asset media type is invalid",
            false,
        )
    })?;
    let content_length = HeaderValue::from_str(&metadata.len().to_string()).map_err(|_| {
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
        let mut file = file;
        let mut buffer = vec![0u8; FILE_STREAM_CHUNK_BYTES];
        loop {
            match file.read(&mut buffer) {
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
