use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use studio_api::{
    ApiError, ApiErrorCode, ErrorEnvelope, PromptCatalogImportResult, PromptCatalogStatus,
    PromptExpandRequest, PromptTextRequest, SuccessEnvelope,
};
use studio_core::{
    CoreError, StudioCore,
    prompt_service::{PromptExpansionResult, PromptServiceError},
};
use uuid::Uuid;

#[derive(Clone)]
struct PromptRouteState {
    core: Arc<StudioCore>,
}

#[derive(Debug)]
struct PromptHttpError {
    status: StatusCode,
    request_id: Uuid,
    error: ApiError,
}

impl PromptHttpError {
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

    fn from_service(error: PromptServiceError, request_id: Uuid) -> Self {
        match error {
            PromptServiceError::Import(error) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::InvalidRequest,
                format!("Prompt catalogue import failed: {error}"),
                false,
            ),
            PromptServiceError::InvalidRequest(message) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::InvalidRequest,
                message,
                false,
            ),
            PromptServiceError::CatalogUnavailable => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                request_id,
                ApiErrorCode::CatalogUnavailable,
                "Prompt catalogue is not imported",
                false,
            ),
            PromptServiceError::ProfileNotFound => Self::new(
                StatusCode::NOT_FOUND,
                request_id,
                ApiErrorCode::ProfileNotFound,
                "Prompt expansion profile was not found",
                false,
            ),
            PromptServiceError::UnsupportedProfile => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::UnsupportedCapability,
                "Prompt expansion requires an OpenAI-compatible profile",
                false,
            ),
            PromptServiceError::TextModelUnavailable => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::UnsupportedCapability,
                "Prompt expansion textModel is not configured",
                false,
            ),
            PromptServiceError::CredentialUnavailable => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::CredentialUnconfigured,
                "Prompt provider credential is not configured",
                false,
            ),
            PromptServiceError::InvalidProviderEndpoint => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                request_id,
                ApiErrorCode::InvalidRequest,
                "Prompt provider baseUrl must be HTTPS or loopback HTTP without credentials, query, or fragment",
                false,
            ),
            PromptServiceError::ProviderUnavailable => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                request_id,
                ApiErrorCode::ServiceUnavailable,
                "Prompt provider could not be reached",
                true,
            ),
            PromptServiceError::ProviderRateLimited => Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                request_id,
                ApiErrorCode::RateLimited,
                "Prompt provider rate limit was reached",
                true,
            ),
            PromptServiceError::ProviderHttpStatus(status) => Self::new(
                StatusCode::BAD_GATEWAY,
                request_id,
                ApiErrorCode::UpstreamError,
                format!("Prompt provider returned HTTP {status}"),
                (500..600).contains(&status),
            ),
            PromptServiceError::ProviderResponseTooLarge => Self::new(
                StatusCode::BAD_GATEWAY,
                request_id,
                ApiErrorCode::UpstreamError,
                "Prompt provider response exceeded the configured byte limit",
                false,
            ),
            PromptServiceError::ProviderResponseInvalid => Self::new(
                StatusCode::BAD_GATEWAY,
                request_id,
                ApiErrorCode::UpstreamError,
                "Prompt provider returned an invalid response",
                false,
            ),
            PromptServiceError::Core(CoreError::MissingDataDirectory) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                request_id,
                ApiErrorCode::ServiceUnavailable,
                "Studio storage is unavailable",
                true,
            ),
            PromptServiceError::Core(_)
            | PromptServiceError::Storage(_)
            | PromptServiceError::CorruptSnapshot
            | PromptServiceError::StoreUnavailable => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                request_id,
                ApiErrorCode::InternalError,
                "Prompt Core operation failed",
                false,
            ),
        }
    }
}

impl IntoResponse for PromptHttpError {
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PromptCatalogImportRequest {
    #[serde(alias = "folder")]
    folder_path: std::path::PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PromptCompileRequest {
    draft: Value,
    #[serde(default = "all_formats")]
    formats: Vec<String>,
    #[serde(default = "include_negative_default")]
    include_negative: bool,
}

fn all_formats() -> Vec<String> {
    ["moss", "wai", "pony", "animagine", "krea"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn include_negative_default() -> bool {
    true
}

fn request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn success<T: Serialize>(request_id: Uuid, data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope {
        request_id,
        status: "succeeded".into(),
        data,
    })
}

// StudioCore owns the admin-token scope and its comparison policy.
fn authorize_admin_bearer(core: &StudioCore, candidate: &str) -> bool {
    core.authorize_admin_bearer(candidate)
}

async fn authorize_admin(
    State(state): State<PromptRouteState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let id = request_id(request.headers());
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| authorize_admin_bearer(&state.core, token));
    if !authorized {
        return PromptHttpError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "Studio admin token is missing or invalid",
            false,
        )
        .into_response();
    }
    next.run(request).await
}

async fn authorize(
    State(state): State<PromptRouteState>,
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
        return PromptHttpError::new(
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

async fn catalog(
    State(state): State<PromptRouteState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<Option<PromptCatalogStatus>>>, PromptHttpError> {
    let id = request_id(&headers);
    state
        .core
        .prompt_catalog_state()
        .map(|value| success(id, value))
        .map_err(|error| PromptHttpError::from_service(error, id))
}

async fn import_catalog(
    State(state): State<PromptRouteState>,
    headers: HeaderMap,
    Json(input): Json<PromptCatalogImportRequest>,
) -> Result<Json<SuccessEnvelope<PromptCatalogImportResult>>, PromptHttpError> {
    let id = request_id(&headers);
    state
        .core
        .import_prompt_catalog(input.folder_path)
        .map(|value| success(id, value))
        .map_err(|error| PromptHttpError::from_service(error, id))
}

async fn parse(
    State(state): State<PromptRouteState>,
    headers: HeaderMap,
    Json(input): Json<PromptTextRequest>,
) -> Result<Json<SuccessEnvelope<Value>>, PromptHttpError> {
    let id = request_id(&headers);
    let parsed = state
        .core
        .parse_prompt_text(input)
        .map_err(|error| PromptHttpError::from_service(error, id))?;
    let value = serde_json::to_value(parsed).map_err(|_| {
        PromptHttpError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "Prompt parse response could not be serialized",
            false,
        )
    })?;
    Ok(success(id, value))
}

async fn compile(
    State(state): State<PromptRouteState>,
    headers: HeaderMap,
    Json(input): Json<PromptCompileRequest>,
) -> Result<Json<SuccessEnvelope<studio_api::PromptOutputsResponse>>, PromptHttpError> {
    let id = request_id(&headers);
    state
        .core
        .compile_prompt_draft(input.draft, &input.formats, input.include_negative)
        .map(|value| success(id, value))
        .map_err(|error| PromptHttpError::from_service(error, id))
}

async fn expand(
    State(state): State<PromptRouteState>,
    headers: HeaderMap,
    Json(input): Json<PromptExpandRequest>,
) -> Result<Json<SuccessEnvelope<PromptExpansionResult>>, PromptHttpError> {
    let id = request_id(&headers);
    state
        .core
        .expand_prompt(&input)
        .await
        .map(|result| success(id, result))
        .map_err(|error| PromptHttpError::from_service(error, id))
}

/// Standalone prompt subrouter; import is guarded by the native admin scope.
pub fn router(core: Arc<StudioCore>) -> Router {
    let state = PromptRouteState { core };
    let pairing_routes = Router::new()
        .route("/api/v1/prompts/catalog", get(catalog))
        .route("/api/v1/prompts/parse", post(parse))
        .route("/api/v1/prompts/compile", post(compile))
        .route("/api/v1/prompts/expand", post(expand))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    let admin_routes = Router::new()
        .route("/api/v1/prompts/import", post(import_catalog))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authorize_admin,
        ));
    Router::new()
        .merge(pairing_routes)
        .merge(admin_routes)
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compile_request_defaults_all_formats_and_includes_negative() {
        let request: PromptCompileRequest =
            serde_json::from_value(json!({ "draft": "青衣人" })).unwrap();
        assert_eq!(request.formats, all_formats());
        assert!(request.include_negative);
    }

    #[test]
    fn compile_request_preserves_explicit_empty_formats_and_negative_opt_out() {
        let request: PromptCompileRequest = serde_json::from_value(json!({
            "draft": {"text":"sample"},
            "formats": [],
            "includeNegative": false
        }))
        .unwrap();
        assert!(request.formats.is_empty());
        assert!(!request.include_negative);
    }
}
