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
        ComfyAction, ComfyConfig, ComfyError, ComfyGenerateRequest, ComfyService,
        ComfyUiStatus as CoreComfyUiStatus,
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
            ComfyError::InvalidResponse | ComfyError::MissingPromptId => (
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
    let core_for_auth = core;
    let authorize: Authorizer = Arc::new(move |token| core_for_auth.authorize_bearer(token));
    ComfyRouteState {
        config: load_config(&config_path),
        authorize,
    }
}

/// Standalone authenticated subrouter for the locally configured ComfyUI service.
pub fn router(core: Arc<StudioCore>) -> Router {
    router_with_state(state_from_core(core))
}

pub fn router_with_state(state: ComfyRouteState) -> Router {
    Router::new()
        .route("/api/v1/comfyui/status", get(status))
        .route("/api/v1/comfyui/actions", post(action))
        .route("/api/v1/comfyui/generate", post(generate))
        .route("/api/v1/comfyui/history/{prompt_id}", get(history))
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
    let service = configured_service(&state, id)?;
    service
        .perform_action(action)
        .await
        .map(normalize_status)
        .map(|value| success(id, value))
        .map_err(|error| ComfyHttpError::from_service(error, id))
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
            },
        }),
    ))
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
        }
    }

    fn config(base_url: String) -> ComfyConfig {
        ComfyConfig {
            base_url: Some(base_url),
            timeout_ms: 2500,
            launch: None,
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
}
