use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use std::{path::Path as FsPath, sync::Arc};
use studio_api::{
    ApiError, ApiErrorCode, CapabilityStatus, ComfyUiAction, ComfyUiActionRequest, ComfyUiStatus,
    ErrorEnvelope, SuccessEnvelope,
};
use studio_core::{
    StudioCore,
    comfy_service::{
        ComfyAction, ComfyConfig, ComfyError, ComfyGenerateRequest, ComfyOptions, ComfyService,
        ComfyUiStatus as CoreComfyUiStatus, START_POLL_ATTEMPTS, START_POLL_INTERVAL,
    },
};
use uuid::Uuid;

const CONFIG_FILE: &str = "comfyui.json";
const MAX_BODY_BYTES: usize = 32 * 1024;

type Authorizer = Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct ComfyRouteState {
    config: ComfyConfigState,
    authorize: Authorizer,
    core: Option<Arc<StudioCore>>,
}

#[derive(Clone)]
enum ComfyConfigState {
    Missing,
    Invalid(String),
    Ready { service: Arc<ComfyService>, configured: bool },
}

impl ComfyRouteState {
    pub fn capability_status(&self) -> CapabilityStatus {
        let (configured, reason) = match &self.config {
            ComfyConfigState::Missing => (false, "comfyui.json is missing; ComfyUI is unconfigured".to_owned()),
            ComfyConfigState::Invalid(message) => (false, message.clone()),
            ComfyConfigState::Ready { configured: true, .. } => (true, "ComfyUI is configured; availability has not been probed".to_owned()),
            ComfyConfigState::Ready { configured: false, .. } => (false, "ComfyUI baseUrl is not configured".to_owned()),
        };
        CapabilityStatus {
            configured,
            available: None,
            reason: Some(reason),
            observed_at: None,
        }
    }
}

#[derive(Debug)]
struct ComfyHttpError {
    status: StatusCode,
    request_id: Uuid,
    error: ApiError,
}

impl ComfyHttpError {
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

    fn config_invalid(request_id: Uuid, message: String) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            request_id,
            ApiErrorCode::InternalError,
            message,
            false,
        )
    }

    fn from_service(error: ComfyError, request_id: Uuid) -> Self {
        let (status, code, message, retryable) = match error {
            ComfyError::NotConfigured => (
                StatusCode::SERVICE_UNAVAILABLE,
                ApiErrorCode::ServiceUnavailable,
                "ComfyUI is unconfigured; configure comfyui.json locally",
                false,
            ),
            ComfyError::InvalidEndpoint => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "comfyui.json baseUrl must be an HTTP loopback IP URL without credentials, query, or fragment",
                false,
            ),
            ComfyError::InvalidTimeout => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "comfyui.json timeoutMs must be between 100 and 120000 milliseconds",
                false,
            ),
            ComfyError::LaunchNotConfigured => (
                StatusCode::CONFLICT,
                ApiErrorCode::UnsupportedCapability,
                "ComfyUI process launch is not configured in comfyui.json",
                false,
            ),
            ComfyError::InstanceNotOwned => (
                StatusCode::CONFLICT,
                ApiErrorCode::ServiceUnavailable,
                "ComfyUI is reachable but is not owned by this Studio process",
                false,
            ),
            ComfyError::NoOwnedProcess => (
                StatusCode::CONFLICT,
                ApiErrorCode::ServiceUnavailable,
                "This Studio process has no owned ComfyUI child to stop",
                false,
            ),
            ComfyError::ProcessLock => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorCode::InternalError,
                "ComfyUI process state is unavailable",
                false,
            ),
            ComfyError::Process(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                ApiErrorCode::InternalError,
                "ComfyUI process operation failed",
                false,
            ),
            ComfyError::Transport(_) => (
                StatusCode::BAD_GATEWAY,
                ApiErrorCode::UpstreamError,
                "ComfyUI request failed",
                true,
            ),
            ComfyError::HttpStatus(_) => (
                StatusCode::BAD_GATEWAY,
                ApiErrorCode::UpstreamError,
                "ComfyUI rejected the request",
                true,
            ),
            ComfyError::InvalidResponse | ComfyError::MissingPromptId | ComfyError::MissingOutputImage | ComfyError::ResponseTooLarge | ComfyError::WorkflowFailed => (
                StatusCode::BAD_GATEWAY,
                ApiErrorCode::UpstreamError,
                "ComfyUI returned an invalid response",
                true,
            ),
            ComfyError::WorkflowNotSelected => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "No ComfyUI workflow is selected in comfyui.json",
                false,
            ),
            ComfyError::WorkflowNotFound(_) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "The selected ComfyUI workflow is not configured",
                false,
            ),
            ComfyError::InvalidWorkflow(_) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "The selected ComfyUI workflow is invalid",
                false,
            ),
            ComfyError::EmptyPrompt => (
                StatusCode::UNPROCESSABLE_ENTITY,
                ApiErrorCode::InvalidRequest,
                "Prompt must not be empty",
                false,
            ),
            // 校验失败的消息本身就要原样给用户看，所以在这里直接返回，
            // 不参与下面那张 (status, code, &str, retryable) 的静态映射表。
            ComfyError::InvalidParam(message) => {
                return Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    request_id,
                    ApiErrorCode::InvalidRequest,
                    message,
                    false,
                )
            }
        };
        Self::new(status, request_id, code, message, retryable)
    }
}

impl IntoResponse for ComfyHttpError {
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ComfyQueuedReceipt {
    prompt_id: String,
    queued: bool,
    /// 实际使用的 seed（seed 传 -1 时由工作流现抽）；自定义工作流没有这个值。
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    /// 合规化时做过的调整，空则不出这个字段（老客户端不用改）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    adjustments: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ComfyHistoryState {
    prompt_id: String,
    state: &'static str,
    completed: Option<bool>,
}

/// Loads one configuration snapshot shared by capabilities and the HTTP router.
pub fn state_from_core(core: Arc<StudioCore>) -> ComfyRouteState {
    let config_path = core.data_dir().join(CONFIG_FILE);
    let core_for_auth = core.clone();
    let authorize: Authorizer = Arc::new(move |token| core_for_auth.authorize_bearer(token));
    ComfyRouteState {
        config: load_config(&config_path),
        authorize,
        core: Some(core),
    }
}

/// Standalone authenticated subrouter for the locally configured ComfyUI service.
#[allow(dead_code)]
pub fn router(core: Arc<StudioCore>) -> Router {
    router_with_state(state_from_core(core))
}

pub fn router_with_state(state: ComfyRouteState) -> Router {
    Router::new()
        .route("/api/v1/comfyui/status", get(status))
        .route("/api/v1/comfyui/actions", post(action))
        .route("/api/v1/comfyui/generate", post(generate))
        .route("/api/v1/comfyui/options", get(options))
        .route("/api/v1/comfyui/history/{prompt_id}", get(history))
        .route("/api/v1/comfyui/import/{prompt_id}", post(import_output))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authorize_request,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

fn load_config(path: &FsPath) -> ComfyConfigState {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ComfyConfigState::Missing;
        }
        Err(_) => {
            return ComfyConfigState::Invalid(
                "comfyui.json could not be read; check local file access".into(),
            );
        }
    };
    let config = match serde_json::from_slice::<ComfyConfig>(&bytes) {
        Ok(config) => config,
        Err(error) => {
            return ComfyConfigState::Invalid(format!(
                "comfyui.json is invalid or incomplete (line {}, column {})",
                error.line(),
                error.column()
            ));
        }
    };
    let configured = config.base_url.is_some();
    match ComfyService::new(config) {
        Ok(service) => ComfyConfigState::Ready { service: Arc::new(service), configured },
        Err(error) => ComfyConfigState::Invalid(config_error_message(error)),
    }
}

fn config_error_message(error: ComfyError) -> String {
    let detail = match error {
        ComfyError::InvalidTimeout => "timeoutMs must be between 100 and 120000 milliseconds",
        ComfyError::InvalidEndpoint => {
            "baseUrl must be an HTTP loopback IP URL without credentials, query, or fragment"
        }
        ComfyError::Transport(_) => "the local ComfyUI HTTP client could not be initialized",
        _ => "the ComfyUI configuration is invalid",
    };
    format!("comfyui.json has invalid configuration: {detail}")
}

fn request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

async fn authorize_request(
    State(state): State<ComfyRouteState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let id = request_id(request.headers());
    let authorized = bearer_token(request.headers()).is_some_and(|token| (state.authorize)(token));
    if !authorized {
        return ComfyHttpError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "Studio pairing token is missing or invalid",
            false,
        )
        .into_response();
    }
    next.run(request).await
}

fn success<T: Serialize>(request_id: Uuid, data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope {
        request_id,
        status: "succeeded".into(),
        data,
    })
}

fn configured_service(
    state: &ComfyRouteState,
    request_id: Uuid,
) -> Result<&Arc<ComfyService>, ComfyHttpError> {
    match &state.config {
        ComfyConfigState::Ready { service, .. } => Ok(service),
        ComfyConfigState::Missing => Err(ComfyHttpError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            request_id,
            ApiErrorCode::ServiceUnavailable,
            "ComfyUI is unconfigured; comfyui.json is missing",
            false,
        )),
        ComfyConfigState::Invalid(message) => {
            Err(ComfyHttpError::config_invalid(request_id, message.clone()))
        }
    }
}

async fn status(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<ComfyUiStatus>>, ComfyHttpError> {
    let id = request_id(&headers);
    match &state.config {
        ComfyConfigState::Missing => Ok(success(id, unconfigured_status())),
        ComfyConfigState::Invalid(message) => {
            Err(ComfyHttpError::config_invalid(id, message.clone()))
        }
        ComfyConfigState::Ready { service, .. } => {
            Ok(success(id, normalize_status(service.status().await)))
        }
    }
}

async fn action(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
    Json(input): Json<ComfyUiActionRequest>,
) -> Result<Json<SuccessEnvelope<ComfyUiStatus>>, ComfyHttpError> {
    let id = request_id(&headers);
    let action = match input.action {
        ComfyUiAction::Start => ComfyAction::Start,
        ComfyUiAction::Idle => ComfyAction::Idle,
        ComfyUiAction::Stop => ComfyAction::Stop,
        ComfyUiAction::Status => {
            return Err(ComfyHttpError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "Use GET /api/v1/comfyui/status to read ComfyUI status",
                false,
            ));
        }
    };
    let service = configured_service(&state, id)?.clone();
    let status = service
        .perform_action(action)
        .await
        .map(normalize_status)
        .map_err(|error| ComfyHttpError::from_service(error, id))?;
    // start 只负责把进程拉起来就返回。就绪轮询（90 次 × 1 秒）丢进后台任务，
    // 否则一次 HTTP 请求要挂将近一分半，界面上看起来像卡死；就绪与否由 status 的 phase 反映。
    if action == ComfyAction::Start && status.phase.as_deref() == Some("starting") {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .wait_until_ready(START_POLL_ATTEMPTS, START_POLL_INTERVAL)
                .await;
        });
    }
    Ok(success(id, status))
}

async fn generate(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
    Json(input): Json<ComfyGenerateRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<ComfyQueuedReceipt>>), ComfyHttpError> {
    let id = request_id(&headers);
    let service = configured_service(&state, id)?;
    let receipt = service
        .generate(input)
        .await
        .map_err(|error| ComfyHttpError::from_service(error, id))?;
    if !valid_prompt_id(&receipt.prompt_id) {
        return Err(ComfyHttpError::new(
            StatusCode::BAD_GATEWAY,
            id,
            ApiErrorCode::UpstreamError,
            "ComfyUI returned an invalid promptId",
            true,
        ));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(SuccessEnvelope {
            request_id: id,
            status: "queued".into(),
            data: ComfyQueuedReceipt {
                prompt_id: receipt.prompt_id,
                queued: true,
                seed: receipt.seed,
                adjustments: receipt.adjustments,
            },
        }),
    ))
}

/// 列出 ComfyUI 里现成的模型 / 采样器 / 调度器，给界面填下拉框。
/// 上游取不到时返回空数组（界面降级成手填），而不是整个请求报错。
async fn options(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<ComfyOptions>>, ComfyHttpError> {
    let id = request_id(&headers);
    let service = configured_service(&state, id)?;
    Ok(success(id, service.options().await))
}

async fn import_output(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
    Path(prompt_id): Path<String>,
) -> Result<(StatusCode, Json<SuccessEnvelope<studio_api::JobReceipt>>), ComfyHttpError> {
    let id = request_id(&headers);
    if !valid_prompt_id(&prompt_id) {
        return Err(ComfyHttpError::new(StatusCode::BAD_REQUEST, id, ApiErrorCode::InvalidRequest, "promptId must contain only ASCII letters, digits, hyphens, or underscores", false));
    }
    let service = configured_service(&state, id)?;
    let output = service.completed_output(&prompt_id).await.map_err(|error| ComfyHttpError::from_service(error, id))?;
    let core = state.core.as_ref().ok_or_else(|| ComfyHttpError::new(StatusCode::INTERNAL_SERVER_ERROR, id, ApiErrorCode::InternalError, "Studio job storage is unavailable", false))?;
    let (receipt, _) = core.import_comfy_image(id, &prompt_id, &output.bytes).map_err(|_| ComfyHttpError::new(StatusCode::BAD_GATEWAY, id, ApiErrorCode::UpstreamError, "ComfyUI output could not be decoded or stored", false))?;
    Ok((StatusCode::OK, success(id, receipt)))
}

async fn history(
    State(state): State<ComfyRouteState>,
    headers: HeaderMap,
    Path(prompt_id): Path<String>,
) -> Result<Json<SuccessEnvelope<ComfyHistoryState>>, ComfyHttpError> {
    let id = request_id(&headers);
    if !valid_prompt_id(&prompt_id) {
        return Err(ComfyHttpError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "promptId must contain only ASCII letters, digits, hyphens, or underscores",
            false,
        ));
    }
    let service = configured_service(&state, id)?;
    let raw = service
        .history(&prompt_id)
        .await
        .map_err(|error| ComfyHttpError::from_service(error, id))?;
    Ok(success(id, project_history_state(&prompt_id, &raw)))
}

fn valid_prompt_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn project_history_state(prompt_id: &str, raw: &serde_json::Value) -> ComfyHistoryState {
    let entry = raw.get(prompt_id).unwrap_or(raw);
    let status = entry.get("status");
    let completed = status
        .and_then(|value| value.get("completed"))
        .and_then(serde_json::Value::as_bool);
    let status_text = status
        .and_then(|value| value.get("status_str"))
        .and_then(serde_json::Value::as_str);
    let state = match status_text {
        Some("success") => "succeeded",
        Some("error") => "failed",
        Some("running") => "running",
        Some("pending" | "queued") => "queued",
        _ if completed == Some(true) => "completed",
        _ => "unknown",
    };
    ComfyHistoryState {
        prompt_id: prompt_id.to_owned(),
        state,
        completed,
    }
}

fn unconfigured_status() -> ComfyUiStatus {
    ComfyUiStatus {
        configured: false,
        available: None,
        phase: Some("unknown".into()),
        model_loaded: None,
        vram_total_mib: None,
        vram_used_mib: None,
        reason: Some("comfyui.json is missing; ComfyUI is unconfigured".into()),
        observed_at: None,
    }
}

fn normalize_status(status: CoreComfyUiStatus) -> ComfyUiStatus {
    ComfyUiStatus {
        configured: status.configured,
        available: status.available,
        phase: status
            .phase
            .or_else(|| (!status.configured).then(|| "unknown".into())),
        model_loaded: status.model_loaded,
        vram_total_mib: status.vram_total_mib,
        vram_used_mib: status.vram_used_mib,
        reason: status.reason,
        observed_at: status.observed_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        path::PathBuf,
        thread::{self, JoinHandle},
    };

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!("studio-comfy-routes-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn test_state(path: &FsPath) -> ComfyRouteState {
        ComfyRouteState {
            config: load_config(path),
            authorize: Arc::new(|token| token == "test-token"),
            core: None,
        }
    }

    fn config(base_url: String) -> ComfyConfig {
        ComfyConfig {
            base_url: Some(base_url),
            timeout_ms: 2500,
            launch: None,
            input_dir: None,
            selected_workflow: Some("local-test".into()),
            workflows: BTreeMap::from([(
                "local-test".into(),
                studio_core::comfy_service::SelectedWorkflow {
                    graph: json!({"4":{"inputs":{"text":"old"}}}),
                    positive_prompt: studio_core::comfy_service::PromptBinding {
                        node_id: "4".into(),
                        input_name: "text".into(),
                    },
                },
            )]),
        }
    }

    fn write_config(dir: &FsPath, base_url: String) -> PathBuf {
        let path = dir.join(CONFIG_FILE);
        std::fs::write(&path, serde_json::to_vec(&config(base_url)).unwrap()).unwrap();
        path
    }

    fn mock_server(body: &'static str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            request
        });
        (format!("http://{address}"), task)
    }

    fn mock_history_and_view_server() -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let mut paths = Vec::new();
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let path = request.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                paths.push(path.clone());
                let body: Vec<u8> = if path.starts_with("/history/") {
                    let prompt_id = path.trim_start_matches("/history/");
                    let status = if prompt_id == "prompt-failed" {
                        serde_json::json!({"status_str": "error", "completed": false})
                    } else {
                        serde_json::json!({"status_str": "success", "completed": true})
                    };
                    serde_json::json!({(prompt_id): {
                        "status": status,
                        "outputs": {"1": {"images": [
                            {"filename": "preview.png", "type": "temp"},
                            {"filename": "missing-type.png"},
                            {"filename": "final.png", "type": "output"}
                        ]}}
                    }}).to_string().into_bytes()
                } else {
                    vec![137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,6,0,0,0,31,21,196,137,0,0,0,13,73,68,65,84,120,156,99,96,248,207,240,0,5,0,1,255,137,153,61,29,0,0,0,0,73,69,78,68,174,66,96,130]
                };
                let content_type = if path.starts_with("/history/") { "application/json" } else { "image/png" };
                let header = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
            paths
        });
        (format!("http://{address}"), task)
    }

    fn read_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            let Some(header_end) = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|index| index + 4)
            else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if request.len() >= header_end + content_length {
                break;
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    async fn loopback_http_request(address: std::net::SocketAddr, method: &str, path: &str) -> (u16, Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer test-token\r\nX-Request-Id: 00000000-0000-4000-8000-000000000001\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
        let headers = String::from_utf8_lossy(&response[..split]);
        let status = headers.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
        let body: Value = serde_json::from_slice(&response[split + 4..]).unwrap();
        (status, body)
    }

    #[tokio::test]
    async fn loopback_router_imports_only_completed_output_and_is_idempotent() {
        let (base_url, comfy_task) = mock_history_and_view_server();
        let dir = temp_dir();
        let config_path = write_config(&dir, base_url);
        let core = Arc::new(StudioCore::open_at_with_test_tokens(dir.join("core"), "test-token", "admin-test-token").unwrap());
        let mut state = test_state(&config_path);
        state.core = Some(core.clone());
        let gallery_core = core.clone();
        let app = Router::new()
            .route("/api/v1/gallery/recent", get(move || {
                let core = gallery_core.clone();
                async move { Json(core.gallery_recent(12, None).unwrap()) }
            }))
            .merge(router_with_state(state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

        let (history_status, history_body) = loopback_http_request(address, "GET", "/api/v1/comfyui/history/prompt-one").await;
        assert_eq!(history_status, 200);
        assert_eq!(history_body["data"]["state"], "succeeded");
        let (first_status, first) = loopback_http_request(address, "POST", "/api/v1/comfyui/import/prompt-one").await;
        assert_eq!(first_status, 200);
        let (again_status, again) = loopback_http_request(address, "POST", "/api/v1/comfyui/import/prompt-one").await;
        assert_eq!(again_status, 200);
        assert_eq!(first["data"]["jobId"], again["data"]["jobId"]);
        let (collision_status, collision) = loopback_http_request(address, "POST", "/api/v1/comfyui/import/prompt-two").await;
        assert_eq!(collision_status, 502);
        assert_eq!(collision["error"]["code"], "upstream_error");
        let (failed_status, _) = loopback_http_request(address, "POST", "/api/v1/comfyui/import/prompt-failed").await;
        assert_eq!(failed_status, 502);
        let (gallery_status, gallery) = loopback_http_request(address, "GET", "/api/v1/gallery/recent").await;
        assert_eq!(gallery_status, 200);
        assert_eq!(gallery["items"].as_array().unwrap().len(), 1);

        let upstream_paths = comfy_task.join().unwrap();
        assert_eq!(upstream_paths.len(), 8);
        assert!(upstream_paths[0].starts_with("/history/prompt-one"));
        assert!(upstream_paths[1].starts_with("/history/prompt-one"));
        assert!(upstream_paths[2].starts_with("/view?filename=final.png"));
        assert!(upstream_paths[3].starts_with("/history/prompt-one"));
        assert!(upstream_paths[4].starts_with("/view?filename=final.png"));
        assert!(upstream_paths[5].starts_with("/history/prompt-two"));
        assert!(upstream_paths[6].starts_with("/view?filename=final.png"));
        assert!(upstream_paths[7].starts_with("/history/prompt-failed"));
        server.abort();
        let _ = server.await;
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn missing_config_reports_unknown_unconfigured_without_network() {
        let dir = temp_dir();
        let state = test_state(&dir.join(CONFIG_FILE));
        let result = status(State(state), HeaderMap::new()).await.unwrap();
        assert!(!result.0.data.configured);
        assert_eq!(result.0.data.available, None);
        assert_eq!(result.0.data.phase.as_deref(), Some("unknown"));
        assert!(
            result
                .0
                .data
                .reason
                .as_deref()
                .unwrap()
                .contains("comfyui.json")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn malformed_config_has_cause_without_echoing_data_path() {
        let dir = temp_dir();
        let path = dir.join(CONFIG_FILE);
        std::fs::write(&path, b"{ invalid json").unwrap();
        let state = test_state(&path);
        let error = status(State(state), HeaderMap::new()).await.unwrap_err();
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(error.error.message.contains("comfyui.json"));
        assert!(!error.error.message.contains(dir.to_string_lossy().as_ref()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn lifecycle_actions_are_fixed_and_do_not_run_without_config() {
        let dir = temp_dir();
        let state = test_state(&dir.join(CONFIG_FILE));
        for requested_action in [
            ComfyUiAction::Start,
            ComfyUiAction::Idle,
            ComfyUiAction::Stop,
        ] {
            let error = action(
                State(state.clone()),
                HeaderMap::new(),
                Json(ComfyUiActionRequest {
                    action: requested_action,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        }
        let error = action(
            State(state),
            HeaderMap::new(),
            Json(ComfyUiActionRequest {
                action: ComfyUiAction::Status,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_REQUEST);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn generate_returns_accepted_queued_receipt_using_loopback_mock() {
        let (base_url, task) = mock_server(r#"{"prompt_id":"mock-prompt-1"}"#);
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        let result = generate(
            State(state),
            HeaderMap::new(),
            Json(ComfyGenerateRequest {
                prompt: "test prompt".into(),
                workflow: None,
                params: None,
            }),
        )
        .await
        .unwrap();
        let (status_code, Json(envelope)) = result;
        assert_eq!(status_code, StatusCode::ACCEPTED);
        assert_eq!(envelope.status, "queued");
        assert_eq!(envelope.data.prompt_id, "mock-prompt-1");
        assert!(envelope.data.queued);
        let request = task.join().unwrap();
        assert!(request.starts_with("POST /prompt HTTP/1.1\r\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn generate_does_not_echo_url_shaped_prompt_ids() {
        let (base_url, task) = mock_server(r#"{"prompt_id":"https://untrusted.invalid/path"}"#);
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        let error = generate(
            State(state),
            HeaderMap::new(),
            Json(ComfyGenerateRequest {
                prompt: "test prompt".into(),
                workflow: None,
                params: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        assert!(!error.error.message.contains("untrusted.invalid"));
        let _ = task.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn history_exposes_state_only_not_workflow_paths_or_urls() {
        let (base_url, task) = mock_server(
            r#"{"mock-prompt-1":{"status":{"status_str":"success","completed":true},"prompt":["raw-workflow"],"outputs":{"x":{"filename":"C:\\private\\image.png","url":"https://example.invalid/image.png"}}}}"#,
        );
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        let result = history(State(state), HeaderMap::new(), Path("mock-prompt-1".into()))
            .await
            .unwrap();
        assert_eq!(result.0.data.state, "succeeded");
        assert_eq!(result.0.data.completed, Some(true));
        let projected = serde_json::to_value(result.0.data).unwrap();
        assert_eq!(projected.as_object().unwrap().len(), 3);
        assert!(projected.get("outputs").is_none());
        assert!(!projected.to_string().contains("private"));
        assert!(!projected.to_string().contains("example.invalid"));
        let request = task.join().unwrap();
        assert!(request.starts_with("GET /history/mock-prompt-1 HTTP/1.1\r\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bearer_header_requires_exact_scheme_and_authorizer_acceptance() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer test-token".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("test-token"));
        let authorize: Authorizer = Arc::new(|token| token == "test-token");
        assert!(authorize(bearer_token(&headers).unwrap()));
        headers.insert(header::AUTHORIZATION, "bearer test-token".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
    }

    #[test]
    fn history_status_text_is_allowlisted() {
        let raw: Value =
            json!({"status":{"status_str":"https://untrusted.invalid/path","completed":false}});
        let projection = project_history_state("id", &raw);
        assert_eq!(projection.state, "unknown");
    }

    /// 占一个端口再放掉：给"应该在发请求前就被拦下"的用例一个永远连不上的地址。
    fn unused_base_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{address}")
    }

    #[tokio::test]
    async fn generate_forwards_danfang_overrides_and_returns_actual_seed() {
        let (base_url, task) = mock_server(r#"{"prompt_id":"mock-prompt-2"}"#);
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        // 走真实反序列化路径，顺带确认 camelCase 字段名对得上。
        let request: ComfyGenerateRequest = serde_json::from_value(json!({
            "prompt": "a red fox",
            "workflow": "danfang",
            "params": {
                "steps": 20, "cfg": 4.5, "width": 832, "height": 1216, "seed": 1234,
                "ckpt": "custom.safetensors", "sampler": "euler", "scheduler": "normal",
                "batch": 2, "prefix": "test-prefix"
            }
        }))
        .unwrap();
        let result = generate(State(state), HeaderMap::new(), Json(request))
            .await
            .unwrap();
        let (status_code, Json(envelope)) = result;
        assert_eq!(status_code, StatusCode::ACCEPTED);
        assert_eq!(envelope.data.seed, Some(1234));
        assert!(envelope.data.adjustments.is_empty());

        let raw_request = task.join().unwrap();
        let body: Value = serde_json::from_str(raw_request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        let graph = &body["prompt"];
        assert_eq!(graph["9"]["inputs"]["steps"], 20);
        assert_eq!(graph["9"]["inputs"]["cfg"], 4.5);
        assert_eq!(graph["9"]["inputs"]["sampler_name"], "euler");
        assert_eq!(graph["9"]["inputs"]["scheduler"], "normal");
        assert_eq!(graph["9"]["inputs"]["seed"], 1234);
        assert_eq!(graph["1"]["inputs"]["ckpt_name"], "custom.safetensors");
        assert_eq!(graph["8"]["inputs"]["width"], 832);
        assert_eq!(graph["8"]["inputs"]["height"], 1216);
        assert_eq!(graph["8"]["inputs"]["batch_size"], 2);
        assert_eq!(graph["12"]["inputs"]["filename_prefix"], "test-prefix");
        assert_eq!(graph["6"]["inputs"]["text"], "a red fox");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn generate_rejects_invalid_danfang_params_with_readable_message() {
        let dir = temp_dir();
        let path = write_config(&dir, unused_base_url());
        let state = test_state(&path);
        let request: ComfyGenerateRequest = serde_json::from_value(json!({
            "prompt": "a red fox",
            "workflow": "danfang",
            "params": {"steps": 0}
        }))
        .unwrap();
        let error = generate(State(state), HeaderMap::new(), Json(request))
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        // 校验必须说清哪个字段、允许范围是多少，而不是一句 "invalid request"。
        assert!(error.error.message.contains("步数"));
        assert!(error.error.message.contains("1 到 150"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn generate_reports_snapped_dimension_in_adjustments() {
        let (base_url, task) = mock_server(r#"{"prompt_id":"mock-prompt-3"}"#);
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        let request: ComfyGenerateRequest = serde_json::from_value(json!({
            "prompt": "a red fox",
            "workflow": "danfang",
            "params": {"width": 900}
        }))
        .unwrap();
        let (_, Json(envelope)) = generate(State(state), HeaderMap::new(), Json(request))
            .await
            .unwrap();
        assert_eq!(envelope.data.adjustments.len(), 1);
        assert!(envelope.data.adjustments[0].contains("900"));
        assert!(envelope.data.adjustments[0].contains("896"));
        let _ = task.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn mock_object_info_server() -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let mut paths = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let path = request
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .to_owned();
                paths.push(path.clone());
                let body = if path.ends_with("CheckpointLoaderSimple") {
                    r#"{"CheckpointLoaderSimple":{"input":{"required":{"ckpt_name":[["a.safetensors","b.safetensors"]]}}}}"#
                } else {
                    r#"{"KSampler":{"input":{"required":{"sampler_name":[["euler","dpmpp_2m"]],"scheduler":[["normal","karras"]]}}}}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
            paths
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn options_route_returns_local_choice_lists() {
        let (base_url, task) = mock_object_info_server();
        let dir = temp_dir();
        let path = write_config(&dir, base_url);
        let state = test_state(&path);
        let result = options(State(state), HeaderMap::new()).await.unwrap();
        assert_eq!(result.0.data.ckpt, ["a.safetensors", "b.safetensors"]);
        assert_eq!(result.0.data.sampler, ["euler", "dpmpp_2m"]);
        assert_eq!(result.0.data.scheduler, ["normal", "karras"]);
        let paths = task.join().unwrap();
        assert_eq!(paths.len(), 3);
        assert!(paths[0].starts_with("/object_info/CheckpointLoaderSimple"));
        assert!(paths[1].starts_with("/object_info/KSampler"));
        assert!(paths[2].starts_with("/object_info/KSampler"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn options_route_degrades_to_empty_lists_when_upstream_is_down() {
        let dir = temp_dir();
        let path = write_config(&dir, unused_base_url());
        let state = test_state(&path);
        let result = options(State(state), HeaderMap::new()).await.unwrap();
        assert!(result.0.data.ckpt.is_empty());
        assert!(result.0.data.sampler.is_empty());
        assert!(result.0.data.scheduler.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
