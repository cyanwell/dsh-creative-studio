use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Instant};
use studio_api::{ApiError, ApiErrorCode, ErrorEnvelope, SuccessEnvelope};
use studio_core::{
    StudioCore,
    agent_activity::AgentActivityLog,
    midi_service::MidiService,
    storyboard_service::{
        StoryboardAssembleResult, StoryboardCreateRequest, StoryboardProject, StoryboardService,
        StoryboardServiceError, StoryboardUpdateRequest,
    },
    video_service::VideoService,
};
use uuid::Uuid;

const MAX_STORYBOARD_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct StoryboardRouteState {
    pub core: Arc<StudioCore>,
    pub storyboard: Arc<StoryboardService>,
    pub video: Option<Arc<VideoService>>,
    pub midi: Arc<MidiService>,
    pub activity: Arc<AgentActivityLog>,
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

pub(crate) fn validate_identifier(raw: &str, label: &str) -> Result<String, String> {
    crate::midi_routes::validate_identifier(raw, label)
}

pub(crate) fn map_storyboard_error(error: StoryboardServiceError, id: Uuid) -> HttpApiError {
    match error {
        StoryboardServiceError::NotFound(message) => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            if message.trim().is_empty() {
                "Storyboard resource was not found".to_owned()
            } else {
                message
            },
            false,
        ),
        StoryboardServiceError::InvalidRequest(message) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            if message.trim().is_empty() {
                "Storyboard request is invalid".to_owned()
            } else {
                message
            },
            false,
        ),
        StoryboardServiceError::Video(err) => {
            use studio_core::video_service::VideoServiceError;
            match err {
                VideoServiceError::ToolUnavailable => HttpApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    id,
                    ApiErrorCode::UnsupportedCapability,
                    "FFmpeg or ffprobe is unavailable",
                    true,
                ),
                VideoServiceError::InvalidRequest(msg) => HttpApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    id,
                    ApiErrorCode::InvalidRequest,
                    msg,
                    false,
                ),
                VideoServiceError::InvalidMedia => HttpApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    id,
                    ApiErrorCode::InvalidRequest,
                    "Storyboard video asset is invalid",
                    false,
                ),
                VideoServiceError::ProjectNotFound
                | VideoServiceError::MediaNotFound
                | VideoServiceError::AssetNotFound
                | VideoServiceError::ExportJobNotFound => HttpApiError::new(
                    StatusCode::NOT_FOUND,
                    id,
                    ApiErrorCode::JobNotFound,
                    "Referenced video resource was not found",
                    false,
                ),
                _ => HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    "Storyboard video assembly failed",
                    false,
                ),
            }
        }
        StoryboardServiceError::Midi(err) => crate::midi_routes::map_midi_error(err, id).into(),
        StoryboardServiceError::Gallery(msg) => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            if msg.trim().is_empty() {
                "Storyboard gallery lookup failed".to_owned()
            } else {
                msg
            },
            false,
        ),
        StoryboardServiceError::Db(_)
        | StoryboardServiceError::Io(_)
        | StoryboardServiceError::Json(_)
        | StoryboardServiceError::Lock => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Storyboard service operation failed",
            false,
        ),
    }
}

impl From<crate::midi_routes::HttpApiError> for HttpApiError {
    fn from(err: crate::midi_routes::HttpApiError) -> Self {
        let status = match err.error.code {
            ApiErrorCode::JobNotFound | ApiErrorCode::ProfileNotFound => StatusCode::NOT_FOUND,
            ApiErrorCode::InvalidRequest => StatusCode::UNPROCESSABLE_ENTITY,
            ApiErrorCode::UnsupportedCapability | ApiErrorCode::ServiceUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            ApiErrorCode::UpstreamError => StatusCode::BAD_GATEWAY,
            ApiErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            request_id: Uuid::new_v4(),
            error: err.error,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardListResponse {
    pub storyboards: Vec<StoryboardProject>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardDeleteResponse {
    pub deleted: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindShotRequest {
    pub job_id: String,
    pub asset_id: String,
}

/// Bearer 鉴权分镜路由组（`/api/v1/storyboards...`）。
pub fn router_with_state(state: StoryboardRouteState) -> Router {
    Router::new()
        .route(
            "/api/v1/storyboards",
            get(list_storyboards).post(create_storyboard),
        )
        .route(
            "/api/v1/storyboards/{id}",
            get(get_storyboard)
                .put(update_storyboard)
                .delete(delete_storyboard),
        )
        .route(
            "/api/v1/storyboards/{id}/shots/{shot_id}/bind",
            post(bind_shot),
        )
        .route(
            "/api/v1/storyboards/{id}/assemble",
            post(assemble_storyboard_desktop),
        )
        .layer(DefaultBodyLimit::max(MAX_STORYBOARD_HTTP_BODY_BYTES))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .with_state(state)
}

/// 本机 Agent 通道同构分镜路由组（`/api/v1/agent/storyboards...`，由 main.rs 挂载 `authorize_agent` 守卫）。
pub fn agent_router_with_state(state: StoryboardRouteState) -> Router {
    Router::new()
        .route(
            "/api/v1/agent/storyboards",
            get(list_storyboards).post(create_storyboard),
        )
        .route(
            "/api/v1/agent/storyboards/{id}",
            get(get_storyboard)
                .put(update_storyboard)
                .delete(delete_storyboard),
        )
        .route(
            "/api/v1/agent/storyboards/{id}/shots/{shot_id}/bind",
            post(bind_shot),
        )
        .route(
            "/api/v1/agent/storyboards/{id}/assemble",
            post(assemble_storyboard_agent),
        )
        .layer(DefaultBodyLimit::max(MAX_STORYBOARD_HTTP_BODY_BYTES))
        .with_state(state)
}

async fn authorize(
    State(state): State<StoryboardRouteState>,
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

async fn list_storyboards(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<StoryboardListResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let storyboard = state.storyboard.clone();
    let storyboards = tokio::task::spawn_blocking(move || storyboard.list_projects())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Storyboard list worker failed",
                false,
            )
        })?
        .map_err(|err| map_storyboard_error(err, id))?;
    Ok(success(id, StoryboardListResponse { storyboards }))
}

async fn create_storyboard(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Json(req): Json<StoryboardCreateRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<StoryboardProject>>), HttpApiError> {
    let id = request_id(&headers);
    let storyboard = state.storyboard.clone();
    let project = tokio::task::spawn_blocking(move || storyboard.create_from_script(req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Storyboard create worker failed",
                false,
            )
        })?
        .map_err(|err| map_storyboard_error(err, id))?;
    Ok((StatusCode::CREATED, success(id, project)))
}

async fn get_storyboard(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<StoryboardProject>>, HttpApiError> {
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
    let storyboard = state.storyboard.clone();
    let project = tokio::task::spawn_blocking(move || storyboard.get_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Storyboard query worker failed",
                false,
            )
        })?
        .map_err(|err| map_storyboard_error(err, id))?;
    Ok(success(id, project))
}

async fn update_storyboard(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<StoryboardUpdateRequest>,
) -> Result<Json<SuccessEnvelope<StoryboardProject>>, HttpApiError> {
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
    let storyboard = state.storyboard.clone();
    let project = tokio::task::spawn_blocking(move || storyboard.update_project(&project_id, req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Storyboard update worker failed",
                false,
            )
        })?
        .map_err(|err| map_storyboard_error(err, id))?;
    Ok(success(id, project))
}

async fn delete_storyboard(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<StoryboardDeleteResponse>>, HttpApiError> {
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
    let storyboard = state.storyboard.clone();
    let deleted = tokio::task::spawn_blocking(move || storyboard.delete_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "Storyboard delete worker failed",
                false,
            )
        })?
        .map_err(|err| map_storyboard_error(err, id))?;
    Ok(success(id, StoryboardDeleteResponse { deleted }))
}

async fn bind_shot(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path((project_id, shot_id)): Path<(String, String)>,
    Json(req): Json<BindShotRequest>,
) -> Result<Json<SuccessEnvelope<StoryboardProject>>, HttpApiError> {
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
    let shot_id = validate_identifier(&shot_id, "shotId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
    let storyboard = state.storyboard.clone();
    let project = tokio::task::spawn_blocking(move || {
        storyboard.bind_shot_asset(&project_id, &shot_id, req.job_id, req.asset_id)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Storyboard bind-shot worker failed",
            false,
        )
    })?
    .map_err(|err| map_storyboard_error(err, id))?;
    Ok(success(id, project))
}

pub(crate) async fn assemble_inner(
    core: Arc<StudioCore>,
    storyboard: Arc<StoryboardService>,
    video: Option<Arc<VideoService>>,
    midi: Arc<MidiService>,
    project_id: String,
    id: Uuid,
) -> Result<StoryboardAssembleResult, HttpApiError> {
    let project_id = validate_identifier(&project_id, "projectId").map_err(|message| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            message,
            false,
        )
    })?;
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
        storyboard.assemble_to_video(&project_id, &core, &video_service, &midi)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Storyboard assemble worker failed",
            false,
        )
    })?
    .map_err(|err| map_storyboard_error(err, id))
}

async fn assemble_with_activity(
    state: StoryboardRouteState,
    headers: HeaderMap,
    project_id: String,
    source: &'static str,
) -> Result<Json<SuccessEnvelope<StoryboardAssembleResult>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let result = assemble_inner(
        state.core.clone(),
        state.storyboard.clone(),
        state.video.clone(),
        state.midi.clone(),
        project_id.clone(),
        id,
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(outcome) => {
            let summary = format!(
                "分镜工程「{}」一键装配成片：{} 段画面、{} 条字幕{}",
                outcome.storyboard.title,
                outcome.assembled_clips,
                outcome.assembled_overlays,
                if outcome.bgm_attached { "，已自动合成配乐" } else { "" }
            );
            state.activity.record(
                source,
                "studio_storyboard",
                "assemble",
                summary,
                Some("video".into()),
                Some(outcome.video_project_id.clone()),
                true,
                elapsed_ms,
            );
        }
        Err(err) => {
            state.activity.record(
                source,
                "studio_storyboard",
                "assemble",
                format!("分镜工程一键装配失败：{}", err.error.message),
                Some("storyboard".into()),
                Some(project_id),
                false,
                elapsed_ms,
            );
        }
    }
    Ok(success(id, result?))
}

async fn assemble_storyboard_desktop(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<StoryboardAssembleResult>>, HttpApiError> {
    assemble_with_activity(state, headers, project_id, "desktop").await
}

async fn assemble_storyboard_agent(
    State(state): State<StoryboardRouteState>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> Result<Json<SuccessEnvelope<StoryboardAssembleResult>>, HttpApiError> {
    assemble_with_activity(state, headers, project_id, "agent-api").await
}
