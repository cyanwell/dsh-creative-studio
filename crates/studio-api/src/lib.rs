use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

pub const API_VERSION: &str = "v1";
pub const DEFAULT_API_ORIGIN: &str = "http://127.0.0.1:47321";
pub const GIF_FRAME_COUNT_RANGE: std::ops::RangeInclusive<u8> = 2..=16;
pub const GIF_FRAME_DURATION_RANGE: std::ops::RangeInclusive<u16> = 20..=2000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorCode {
    ServiceUnavailable,
    Unauthorized,
    InvalidRequest,
    ProfileNotFound,
    CredentialUnconfigured,
    UnsupportedCapability,
    CatalogUnavailable,
    UpstreamError,
    RateLimited,
    JobNotFound,
    Cancelled,
    InternalError,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Error)]
#[error("{message}")]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl ApiError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::InvalidRequest,
            message: message.into(),
            retryable: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SuccessEnvelope<T> {
    pub request_id: Uuid,
    pub status: String,
    pub data: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GalleryItem {
    pub job_id: Uuid,
    pub asset_id: Uuid,
    pub media_type: String,
    pub created_at: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GalleryRecentResponse {
    pub items: Vec<GalleryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEnvelope {
    pub request_id: Uuid,
    pub error: ApiError,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

/// Edit request body for OpenAI-compatible image channels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum CompatEditFormat {
    Multipart,
    JsonImageUrlArray,
    FormReferenceImages,
}

impl OutputFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageGenerateRequest {
    pub profile_id: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    /// Literal model size, for example "auto" or "1536x1024". Core forwards the accepted value unchanged.
    pub size: String,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default, alias = "output_format")]
    pub output_format: Option<OutputFormat>,
    #[serde(default, alias = "frame_count")]
    pub frame_count: Option<u8>,
    #[serde(default, alias = "frame_duration_ms")]
    pub frame_duration_ms: Option<u16>,
    #[serde(default, alias = "extra_body")]
    pub extra_body: Option<Value>,
    #[serde(default, alias = "request_id")]
    pub request_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageEditMetadata {
    pub profile_id: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default, alias = "output_format")]
    pub output_format: Option<OutputFormat>,
    #[serde(default, alias = "extra_body")]
    pub extra_body: Option<Value>,
    #[serde(default, alias = "request_id")]
    pub request_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageInput {
    pub filename: String,
    pub media_type: String,
    #[serde(with = "base64_bytes")]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImageEditRequest {
    pub metadata: ImageEditMetadata,
    pub images: Vec<ImageInput>,
}

mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedGifOptions {
    pub frame_count: u8,
    pub frame_duration_ms: u16,
}

pub fn validate_gif_options(
    request: &ImageGenerateRequest,
    has_reference_images: bool,
) -> Result<Option<ValidatedGifOptions>, ApiError> {
    let is_gif = request.output_format == Some(OutputFormat::Gif);
    if !is_gif {
        if request.frame_count.is_some() || request.frame_duration_ms.is_some() {
            return Err(ApiError::invalid(
                "frame_count and frame_duration_ms require output_format=gif",
            ));
        }
        return Ok(None);
    }
    if has_reference_images {
        return Err(ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "GIF output does not support input images".into(),
            retryable: false,
        });
    }
    let frame_count = request.frame_count.unwrap_or(9);
    let frame_duration_ms = request.frame_duration_ms.unwrap_or(200);
    if !GIF_FRAME_COUNT_RANGE.contains(&frame_count) {
        return Err(ApiError::invalid("frame_count must be between 2 and 16"));
    }
    if !GIF_FRAME_DURATION_RANGE.contains(&frame_duration_ms) || frame_duration_ms % 10 != 0 {
        return Err(ApiError::invalid(
            "frame_duration_ms must be 20-2000 and a multiple of 10",
        ));
    }
    Ok(Some(ValidatedGifOptions {
        frame_count,
        frame_duration_ms,
    }))
}

pub fn parse_dimensions(size: &str) -> Result<Option<(u32, u32)>, ApiError> {
    if size == "auto" {
        return Ok(None);
    }
    let (width, height) = size
        .split_once('x')
        .ok_or_else(|| ApiError::invalid("size must be auto or WIDTHxHEIGHT"))?;
    let width: u32 = width
        .parse()
        .map_err(|_| ApiError::invalid("size width is not a positive integer"))?;
    let height: u32 = height
        .parse()
        .map_err(|_| ApiError::invalid("size height is not a positive integer"))?;
    if width == 0 || height == 0 {
        return Err(ApiError::invalid("size dimensions must be positive"));
    }
    Ok(Some((width, height)))
}

/// Validates the GPT Image 2.x exact-size constraints. Other models use their profile capability table.
pub fn validate_gpt_image_2_size(size: &str) -> Result<(), ApiError> {
    let Some((width, height)) = parse_dimensions(size)? else {
        return Ok(());
    };
    let pixels = u64::from(width) * u64::from(height);
    let max_edge = width.max(height);
    let min_edge = width.min(height);
    if width % 16 != 0 || height % 16 != 0 {
        return Err(ApiError::invalid(
            "GPT Image exact dimensions must be multiples of 16",
        ));
    }
    if max_edge > 3840 || pixels < 655_360 || pixels > 8_294_400 || max_edge > min_edge * 3 {
        return Err(ApiError::invalid(
            "size is outside GPT Image dimension, pixel-count, or aspect-ratio limits",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapability {
    /// Exact provider choices: aspect ratios, tiers, or pixel dimensions. Values are forwarded unchanged.
    #[serde(default)]
    pub sizes: Vec<String>,
    /// Aspect ratio -> tier -> exact WIDTHxHEIGHT pixel value.
    #[serde(default)]
    pub size_table: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub supports_custom_size: bool,
    #[serde(default, alias = "qualityOptions")]
    pub qualities: Vec<String>,
    #[serde(default)]
    pub output_formats: Vec<String>,
    #[serde(default, alias = "gifSupport")]
    pub gif_support: bool,
    #[serde(default, alias = "editSupport")]
    pub edit_support: bool,
    /// Channel edit payload shape; absent means the standard multipart format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_format: Option<CompatEditFormat>,
    #[serde(default)]
    pub extra_body: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub text_model: Option<String>,
    pub models: std::collections::BTreeMap<String, ModelCapability>,
    pub credential_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileListResponse {
    pub profiles: Vec<ProfileSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileUpsertRequest {
    pub label: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub text_model: Option<String>,
    pub models: std::collections::BTreeMap<String, ModelCapability>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderCredentialRequest {
    pub credential: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub version: String,
    pub ready: bool,
    pub storage: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityStatus {
    pub configured: bool,
    pub available: Option<bool>,
    pub reason: Option<String>,
    pub observed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesResponse {
    pub profiles: Vec<ProfileSummary>,
    pub prompt_catalog: PromptCatalogStatus,
    pub comfyui: CapabilityStatus,
    pub video: CapabilityStatus,
    pub wd14: CapabilityStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptCatalogStatus {
    pub imported: bool,
    pub tags: u64,
    pub characters: u64,
    pub styles: u64,
    pub source_label: Option<String>,
    pub imported_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactRef {
    pub asset_id: String,
    pub media_type: String,
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JobReceipt {
    pub request_id: Uuid,
    pub job_id: Uuid,
    pub state: JobState,
    pub created_at: String,
    pub updated_at: String,
    pub progress_percent: Option<u8>,
    pub error: Option<ApiError>,
    pub artifacts: Vec<ArtifactRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptTextRequest {
    pub text: String,
    pub show_nsfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptCompileRequest {
    pub draft: Value,
    pub formats: Vec<String>,
    pub include_negative: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptExpandRequest {
    pub profile_id: String,
    pub text_model: Option<String>,
    pub prompt: String,
    pub nsfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptOutputItem {
    pub format: String,
    pub positive: String,
    pub negative: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PromptOutputsResponse {
    pub outputs: Vec<PromptOutputItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptCatalogImportResult {
    pub tags: u64,
    pub characters: u64,
    pub styles: u64,
    pub source_label: String,
    pub imported_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComfyUiAction {
    Status,
    Start,
    Idle,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComfyUiActionRequest {
    pub action: ComfyUiAction,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComfyUiStatus {
    pub configured: bool,
    pub available: Option<bool>,
    pub phase: Option<String>,
    pub model_loaded: Option<bool>,
    pub vram_total_mib: Option<u64>,
    pub vram_used_mib: Option<u64>,
    pub reason: Option<String>,
    pub observed_at: Option<String>,
}

#[derive(Debug, Error)]
pub enum RequestValidationError {
    #[error(transparent)]
    Api(#[from] ApiError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(
        output_format: Option<OutputFormat>,
        frame_count: Option<u8>,
        frame_duration_ms: Option<u16>,
    ) -> ImageGenerateRequest {
        ImageGenerateRequest {
            profile_id: "local-test".into(),
            model: Some("test-image".into()),
            prompt: "a landscape".into(),
            size: "1536x1024".into(),
            quality: None,
            output_format,
            frame_count,
            frame_duration_ms,
            extra_body: None,
            request_id: None,
        }
    }

    #[test]
    fn gif_defaults_and_limits_are_validated() {
        let defaults = validate_gif_options(&request(Some(OutputFormat::Gif), None, None), false)
            .unwrap()
            .unwrap();
        assert_eq!(defaults.frame_count, 9);
        assert_eq!(defaults.frame_duration_ms, 200);
        assert!(
            validate_gif_options(&request(Some(OutputFormat::Gif), Some(1), Some(200)), false)
                .is_err()
        );
        assert!(
            validate_gif_options(&request(Some(OutputFormat::Gif), Some(9), Some(205)), false)
                .is_err()
        );
        assert!(
            validate_gif_options(&request(Some(OutputFormat::Gif), Some(9), Some(200)), true)
                .is_err()
        );
    }

    #[test]
    fn gpt_image_exact_size_guards_do_not_round_values() {
        assert!(validate_gpt_image_2_size("1536x1024").is_ok());
        assert!(validate_gpt_image_2_size("auto").is_ok());
        assert!(validate_gpt_image_2_size("1000x1000").is_err());
        assert_eq!(parse_dimensions("1536x1024").unwrap(), Some((1536, 1024)));
    }

    #[test]
    fn accepts_gui_camel_case_and_dsh_gif_snake_case_without_changing_size() {
        let gui: ImageGenerateRequest = serde_json::from_value(json!({
            "profileId": "local-test", "model": "test-image", "prompt": "a scene", "size": "3:2",
            "outputFormat": "gif", "frameCount": 2, "frameDurationMs": 80
        }))
        .unwrap();
        let dsh: ImageGenerateRequest = serde_json::from_value(json!({
            "profileId": "local-test", "model": "test-image", "prompt": "a scene", "size": "1536x1024",
            "output_format": "gif", "frame_count": 2, "frame_duration_ms": 80
        })).unwrap();
        assert_eq!(gui.size, "3:2");
        assert_eq!(dsh.size, "1536x1024");
        assert_eq!(
            validate_gif_options(&dsh, false)
                .unwrap()
                .unwrap()
                .frame_count,
            2
        );
        assert!(validate_gif_options(&dsh, true).is_err());
    }

    #[test]
    fn model_capabilities_keep_ratio_tier_pixel_choices_and_custom_support() {
        let capability: ModelCapability = serde_json::from_value(json!({
            "sizes": ["3:2", "landscape", "1536x1024"], "supportsCustomSize": true,
            "sizeTable": {"1:1": {"standard": "1024x1024", "high": "2048x2048"}},
            "qualities": ["high"], "outputFormats": ["png", "gif"], "gifSupport": true
        }))
        .unwrap();
        assert_eq!(capability.sizes, ["3:2", "landscape", "1536x1024"]);
        assert_eq!(capability.size_table["1:1"]["high"], "2048x2048");
        assert!(capability.supports_custom_size);
        assert_eq!(capability.qualities, ["high"]);
        assert!(capability.gif_support);
    }

    #[test]
    fn model_capabilities_default_missing_size_table() {
        let capability: ModelCapability =
            serde_json::from_value(json!({"sizes": ["auto"]})).unwrap();
        assert!(capability.size_table.is_empty());
        assert_eq!(capability.edit_format, None);
    }

    #[test]
    fn edit_format_uses_plugin_compatible_camel_case_values() {
        let capability: ModelCapability = serde_json::from_value(json!({
            "editFormat": "jsonImageUrlArray"
        })).unwrap();
        assert_eq!(capability.edit_format, Some(CompatEditFormat::JsonImageUrlArray));
        assert_eq!(serde_json::to_value(capability).unwrap()["editFormat"], "jsonImageUrlArray");
        assert_eq!(serde_json::from_value::<ModelCapability>(json!({
            "editFormat": "formReferenceImages"
        })).unwrap().edit_format, Some(CompatEditFormat::FormReferenceImages));
    }

    #[test]
    fn edit_image_persistence_encodes_bytes_as_base64() {
        let input = ImageInput {
            filename: "ref.png".into(),
            media_type: "image/png".into(),
            bytes: vec![0, 1, 2, 255],
        };
        let encoded = serde_json::to_value(&input).unwrap();
        assert_eq!(encoded["bytes"], "AAEC/w==");
        assert_eq!(
            serde_json::from_value::<ImageInput>(encoded).unwrap(),
            input
        );
    }
}
