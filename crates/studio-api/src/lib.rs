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
    /// 生成这张作品时用的提示词（旧数据可能为空）
    #[serde(default)]
    pub prompt: Option<String>,
    /// 模型标识；旧数据可能为空
    #[serde(default)]
    pub model: Option<String>,
    /// 是否已收藏
    #[serde(default)]
    pub favorite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GalleryRecentResponse {
    pub items: Vec<GalleryItem>,
}

/// 图库查询：游标分页 + 类型筛选 + 关键词 + 只看收藏。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GalleryQuery {
    /// 每页条数，服务端会夹到 1..=96
    #[serde(default)]
    pub limit: Option<usize>,
    /// 上一页最后一条的 created_at；为空表示第一页
    #[serde(default)]
    pub cursor: Option<String>,
    /// 只取这些媒体类型（如 image/gif/video）；空表示全部
    #[serde(default)]
    pub media: Option<String>,
    /// 关键词，匹配提示词与模型
    #[serde(default)]
    pub query: Option<String>,
    /// yes / no / 空（= 全部）
    #[serde(default)]
    pub favorite: Option<String>,
    /// 精确限定某个模型/工作流（如 gpt-image-2.6-sunburst、danfang）。
    ///
    /// ★ 为什么单独开一个字段，而不是塞进 `query`：
    ///   `query` 是**模糊**匹配（提示词或模型名包含即可），用来搜索；
    ///   而「按来源分类」需要的是**精确**等于 —— 搜 "danfang" 会把提示词里带这个词的
    ///   云端图也捞出来，分类就错了。
    ///   丹房的工作流 id 本来就会写进 payload 的 model/workflowId，所以这个字段
    ///   天然继承了丹房的分类。
    #[serde(default)]
    pub model: Option<String>,
}

/// 批量操作的请求体。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GalleryBatchRequest {
    pub asset_ids: Vec<String>,
    /// 收藏批量：true = 全部设为已收藏，false = 全部取消。
    /// 缺省视为 true —— 批量入口最常被用来「把选中的都收起来」。
    #[serde(default = "default_true")]
    pub favorite: bool,
}

fn default_true() -> bool {
    true
}

/// 批量操作的结果：**分开报生效与跳过**。
///
/// 为什么不做成 bool：批量里混着无效 id 时，一个布尔值会让用户
/// 完全看不出是哪几张没生效 —— 他会以为全成功了。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GalleryBatchResponse {
    pub applied: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GalleryPageResponse {
    pub items: Vec<GalleryItem>,
    /// 下一页游标；为空表示没有更多
    pub next_cursor: Option<String>,
    /// 满足条件的总条数（用于界面显示与判断是否到底）
    pub total: usize,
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
    /// 标准 OpenAI multipart 表单 —— 大多数中转站都吃这个。
    Multipart,
    /// OpenAI 的 `images: [{ image_url }]` JSON 契约（如 SenseNova）。
    JsonImageUrlArray,
    /// `reference_images` 表单字段。
    FormReferenceImages,
    /// 硅基流动的 JSON 形状。
    SiliconflowJson,
    /// xAI 的 JSON 形状（`image` 单图 / `images` 多图，不发 size）。
    XaiJson,
    /// 通义千问的 JSON 形状。
    QwenJson,
    /// ModelScope 的**异步任务流**：提交 → 轮询 `/v1/tasks/{id}` → 下载 `output_images`。
    ///
    /// 这一支不只影响编辑：它把**生成**也换成异步任务流，所以要单独标记。
    ModelscopeAsync,
}

/// 七家图生图通道。
///
/// profile 里存的是 slug 字符串，所以这里做的是「双向往返」而不是换一种存法：
/// 旧 profile 写的 "openai" / "openai-compat" 必须原样还能读出来 —— 加枚举是为了让
/// 「配得上却发不出去」在编译期暴露成一支必须填的 match，不是为了迁移数据。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Provider {
    #[serde(rename = "google")]
    Google,
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "openai-compat")]
    OpenAiCompat,
    #[serde(rename = "seedream")]
    Seedream,
    #[serde(rename = "dashscope")]
    DashScope,
    #[serde(rename = "xai")]
    Xai,
    #[serde(rename = "zhipu")]
    Zhipu,
}

impl Provider {
    pub const ALL: [Self; 7] = [
        Self::Google,
        Self::OpenAi,
        Self::OpenAiCompat,
        Self::Seedream,
        Self::DashScope,
        Self::Xai,
        Self::Zhipu,
    ];

    /// 允许大小写与首尾空白：界面里的 provider 是手填文本框，不是下拉框。
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "google" => Some(Self::Google),
            "openai" => Some(Self::OpenAi),
            "openai-compat" => Some(Self::OpenAiCompat),
            "seedream" => Some(Self::Seedream),
            "dashscope" => Some(Self::DashScope),
            "xai" => Some(Self::Xai),
            "zhipu" => Some(Self::Zhipu),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::OpenAi => "openai",
            Self::OpenAiCompat => "openai-compat",
            Self::Seedream => "seedream",
            Self::DashScope => "dashscope",
            Self::Xai => "xai",
            Self::Zhipu => "zhipu",
        }
    }

    /// 报错里给人看的名字。错误信息会直接出现在界面上，slug 认不出是谁。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Google => "Google Gemini",
            Self::OpenAi => "OpenAI",
            Self::OpenAiCompat => "OpenAI 兼容",
            Self::Seedream => "Seedream 即梦",
            Self::DashScope => "DashScope 通义万相",
            Self::Xai => "xAI Grok",
            Self::Zhipu => "智谱 GLM",
        }
    }

    /// 只有这两家是 OpenAI Images 协议：/images/generations + /images/edits，
    /// size 是一个原样转发的字面值。其余五家形状各不相同，各有适配器。
    pub fn uses_openai_images(self) -> bool {
        matches!(self, Self::OpenAi | Self::OpenAiCompat)
    }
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
    /// 一次生成几张（1–4）。None 视为 1；Core 会夹到安全范围。
    #[serde(default)]
    pub count: Option<u8>,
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

/// 档位标签的排序权重（照 dsh-image-gen lib/index.js:27211-27215）：
/// 带 K 的按千像素计、纯数字按 1024 折算，于是 "2K" 与 "2048" 排在同一档 ——
/// 表里两种写法混用也不会错位。
pub fn tier_rank(tier: &str) -> Option<f64> {
    let trimmed = tier.trim();
    let (number, kilo) = if let Some(rest) = trimmed.strip_suffix('K') {
        (rest, true)
    } else if let Some(rest) = trimmed.strip_suffix('k') {
        (rest, true)
    } else {
        (trimmed, false)
    };
    let value: f64 = number.trim().parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(if kilo { value } else { value / 1024.0 })
}

/// 「比例 → 档位 → 尺寸」表里求确切尺寸。
///
/// 语义照 dsh-image-gen lib/index.js:27260-27272，三条都不能松：
/// - **只向下取「不超过请求档位」的最大档，绝不向上** —— 猜高一档就是悄悄多花用户的钱；
/// - 档位名解析不出数值（老 profile 里的 "standard"）时，落到该比例的最低档；
/// - 该比例存在但所有档位都高于请求档位时返回 None，由调用方报错，绝不静默抬高。
///
/// 表里档位名不可解析的条目直接跳过（同 openAICompatTable:27229-27230），
/// 这样一个手误不会把整个比例拖下水。
pub fn size_for_in(
    table: &std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    ratio: &str,
    tier: &str,
) -> Option<String> {
    let tiers = table.get(ratio)?;
    let mut ranked: Vec<(f64, &str)> = tiers
        .iter()
        .filter_map(|(name, size)| tier_rank(name).map(|rank| (rank, size.as_str())))
        .collect();
    if ranked.is_empty() {
        // 档位名全是文字（DashScope 的 "standard"、智谱的 "hd"）：这不是分档表，
        // 而是「每个比例只有一个尺寸」的平表。按字面命中，否则取该比例唯一那档 ——
        // 直接返回 None 会让「配得上」的请求变成「这个清晰度不支持」。
        return tiers.get(tier).cloned().or_else(|| tiers.values().next().cloned());
    }
    ranked.sort_by(|left, right| left.0.total_cmp(&right.0));
    let wanted = tier_rank(tier).unwrap_or(ranked[0].0);
    ranked
        .into_iter()
        .rev()
        .find(|(rank, _)| *rank <= wanted)
        .map(|(_, size)| size.to_owned())
}

impl ModelCapability {
    /// 从比例 + 档位求上游要的确切尺寸（语义见 [`size_for_in`]）。
    pub fn size_for(&self, ratio: &str, tier: &str) -> Option<String> {
        size_for_in(&self.size_table, ratio, tier)
    }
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
    /// 选择器里该显示哪些模型：配置里写的在前（保序），端点发现的追加在后。
    ///
    /// 为什么单独一个字段而不是直接用 models 的 key：
    /// dsh-image-gen 的模型列表 = 配置 id ∪ 发现 id，而 models 只是能力表。
    /// 两者语义不同 —— 有能力表不等于该出现在选择器里，反之亦然。
    /// 前端要的是「能选什么」，不是「配了什么」。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_options: Vec<String>,
    /// 后台正在探测端点支持哪些模型（前端可据此显示「还在探」）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub model_discovery_pending: bool,
}

/// 一个带标签的可选项（比例 / 清晰度 / 模型）。
///
/// 为什么值要带标签：界面上写 "1:1" 不如写「方形」，写 "1K" 不如写「标准（推荐）」。
/// 标签由服务端给，前端不用再维护一份翻译表（也不会两边不一致）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StudioOption {
    pub value: String,
    pub label: String,
}

/// 工作台上「一家通道」该显示成什么样。
///
/// ★ 这是界面与后端的契约，字段一一对应 dsh-image-gen 的 StudioProviderProfile。
///   注意 `default_ratio` / `default_quality` 是**算出来的**，不是常量：
///   默认清晰度必须取自默认比例自己的档位 —— 否则在稀疏表上会直接拒绝或悄悄降采样。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StudioProviderProfile {
    pub provider: String,
    /// 兼容通道的渠道 id；其他通道没有这个字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    pub label: String,
    pub model: String,
    /// 单独的编辑模型；缺省表示沿用生成模型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_model: Option<String>,
    #[serde(default)]
    pub supports_gif: bool,
    #[serde(default)]
    pub supports_gif_editing: bool,
    /// 可选的生成模型；空表示只有默认那一个。
    #[serde(default)]
    pub model_options: Vec<StudioOption>,
    pub configured: bool,
    pub supports_editing: bool,
    pub ratio_options: Vec<StudioOption>,
    pub quality_options: Vec<StudioOption>,
    pub default_ratio: String,
    pub default_quality: String,
}

/// 工作台整体配置：一组通道 + 是否有探测在进行。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StudioConfigResponse {
    pub profiles: Vec<StudioProviderProfile>,
    /// 后台正在探测端点支持哪些模型。前端据此显示「还在探」。
    #[serde(default)]
    pub model_discovery_pending: bool,
    /// 当前 Core 实例挂载的持久化数据目录（防双脑分裂可观测门禁）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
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

impl JobState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactRef {
    pub asset_id: String,
    pub media_type: String,
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// 同时写进工作区的绝对路径。未配置工作区或关掉了 saveToWorkspace 时不出现。
    /// 与 dsh-image-gen 的 savedTo 同名同义（lib/index.js:29193）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_to: Option<String>,
    /// 没写成工作区的原因（写成功时没有这个字段）。
    /// 落工作区失败不该让整次生成失败 —— 用户要的是图，不是目录结构；
    /// 但也不能装作写成功了，所以原因如实带回执。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_error: Option<String>,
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

/// 丹方（内置文生图工作流）的逐字段覆盖参数。
///
/// 每个字段都是 Option：调用方平时只想改其中一两个（换个模型、改宽高、锁 seed），
/// 全量必填会逼客户端复制一遍服务端的默认值 —— 默认值一改，两边就再也对不上。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct DanfangOverrides {
    /// txt2img 或 img2img；决定 graph 走哪条分支。
    pub mode: Option<String>,
    /// 顶层 prompt 非空时以顶层为准，这里仅作后备。
    pub prompt: Option<String>,
    pub negative: Option<String>,
    pub ckpt: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub steps: Option<u32>,
    pub cfg: Option<f64>,
    pub sampler: Option<String>,
    pub scheduler: Option<String>,
    pub denoise: Option<f64>,
    /// -1 表示让工作流随机取一个；实际用到的值会随凭证回传。
    pub seed: Option<i64>,
    pub batch: Option<u32>,
    pub init_image: Option<String>,
    pub ipa_on: Option<bool>,
    pub ipa_ref: Option<String>,
    pub ipa_weight: Option<f64>,
    pub prefix: Option<String>,
}

#[derive(Debug, Error)]
pub enum RequestValidationError {
    #[error(transparent)]
    Api(#[from] ApiError),
}

// ───────────────────── 视频生成 · HTML 动画 · 多轨特效共享协议 ─────────────────────

/// 云端 API 视频生成协议类型。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoProtocol {
    /// 按渠道 provider 与 model 名称自动推导协议。
    #[default]
    Auto,
    /// OpenAI `/videos` 异步视频生成接口（Sora 系列及标准兼容站）。
    OpenAiVideos,
    /// 通用中转站 `/video/generations` 异步提交 + 轮询接口。
    CompatVideoGenerations,
    /// Google Veo（Gemini `predictLongRunning` / operations 轮询）。
    GoogleVeo,
    /// 可灵 Kling 异步任务接口。
    Kling,
    /// Runway 异步视频接口。
    Runway,
    /// 阿里云百炼 DashScope 异步视频合成接口。
    DashScopeVideo,
    /// 火山引擎方舟 Seedance 异步视频接口。
    SeedanceArk,
}

impl VideoProtocol {
    pub const ALL: [Self; 8] = [
        Self::Auto,
        Self::OpenAiVideos,
        Self::CompatVideoGenerations,
        Self::GoogleVeo,
        Self::Kling,
        Self::Runway,
        Self::DashScopeVideo,
        Self::SeedanceArk,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OpenAiVideos => "open-ai-videos",
            Self::CompatVideoGenerations => "compat-video-generations",
            Self::GoogleVeo => "google-veo",
            Self::Kling => "kling",
            Self::Runway => "runway",
            Self::DashScopeVideo => "dash-scope-video",
            Self::SeedanceArk => "seedance-ark",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动识别",
            Self::OpenAiVideos => "OpenAI /videos",
            Self::CompatVideoGenerations => "兼容 /video/generations",
            Self::GoogleVeo => "Google Veo",
            Self::Kling => "可灵 Kling",
            Self::Runway => "Runway",
            Self::DashScopeVideo => "百炼 DashScope",
            Self::SeedanceArk => "方舟 Seedance",
        }
    }
}

/// 云端 API 视频生成请求（文生视频 / 首尾帧图生视频）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoGenerateRequest {
    pub profile_id: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub negative_prompt: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<u32>,
    #[serde(default)]
    pub aspect_ratio: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<u32>,
    /// 图库中的首帧参考图（jobId + assetId）。
    #[serde(default)]
    pub first_frame_job_id: Option<String>,
    #[serde(default)]
    pub first_frame_asset_id: Option<String>,
    /// 图库中的尾帧参考图（jobId + assetId）。
    #[serde(default)]
    pub last_frame_job_id: Option<String>,
    #[serde(default)]
    pub last_frame_asset_id: Option<String>,
    #[serde(default)]
    pub generate_audio: Option<bool>,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub protocol: Option<VideoProtocol>,
    #[serde(default)]
    pub extra_body: Option<Value>,
    /// 生成完成后可选自动挂入指定视频工程时间线。
    #[serde(default)]
    pub attach_to_project_id: Option<String>,
}

impl VideoGenerateRequest {
    pub fn validate(&self) -> Result<(), ApiError> {
        if self.profile_id.trim().is_empty() || self.profile_id.len() > 128 {
            return Err(ApiError::invalid("profileId is required and must be <= 128 bytes"));
        }
        let prompt = self.prompt.trim();
        if prompt.is_empty() || prompt.chars().count() > 4000 {
            return Err(ApiError::invalid("prompt is required and must be <= 4000 characters"));
        }
        if let Some(d) = self.duration_seconds {
            if !(1..=30).contains(&d) {
                return Err(ApiError::invalid("durationSeconds must be between 1 and 30"));
            }
        }
        if let Some(fps) = self.fps {
            if !(8..=60).contains(&fps) {
                return Err(ApiError::invalid("fps must be between 8 and 60"));
            }
        }
        if self.first_frame_job_id.is_some() != self.first_frame_asset_id.is_some() {
            return Err(ApiError::invalid("firstFrameJobId and firstFrameAssetId must be provided together"));
        }
        if self.last_frame_job_id.is_some() != self.last_frame_asset_id.is_some() {
            return Err(ApiError::invalid("lastFrameJobId and lastFrameAssetId must be provided together"));
        }
        if let Some(extra) = &self.extra_body {
            if !extra.is_object() {
                return Err(ApiError::invalid("extraBody must be a JSON object"));
            }
        }
        Ok(())
    }
}

/// HTML/CSS/Canvas/SVG 代码动画确定性逐帧渲染请求。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HtmlAnimationRenderRequest {
    #[serde(default)]
    pub title: Option<String>,
    pub html: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// 导出封装格式："mp4"（默认）或 "webm"。
    #[serde(default)]
    pub format: Option<String>,
    /// WebM 透明通道模式（便于叠作片头/字幕叠加层）。
    #[serde(default)]
    pub transparent: bool,
    /// 渲染完成后可选自动挂入指定视频工程时间线。
    #[serde(default)]
    pub attach_to_project_id: Option<String>,
}

impl HtmlAnimationRenderRequest {
    pub fn resolved_width(&self) -> u32 {
        self.width.unwrap_or(1280)
    }
    pub fn resolved_height(&self) -> u32 {
        self.height.unwrap_or(720)
    }
    pub fn resolved_fps(&self) -> u32 {
        self.fps.unwrap_or(30)
    }
    pub fn resolved_duration_ms(&self) -> u64 {
        self.duration_ms.unwrap_or(4000)
    }
    pub fn resolved_format(&self) -> &str {
        self.format.as_deref().unwrap_or("mp4")
    }

    pub fn validate(&self) -> Result<(), ApiError> {
        if self.html.trim().is_empty() || self.html.len() > 512 * 1024 {
            return Err(ApiError::invalid("html must be non-empty and <= 512 KiB"));
        }
        let w = self.resolved_width();
        let h = self.resolved_height();
        if !(64..=1920).contains(&w) || !(64..=1920).contains(&h) || w % 2 != 0 || h % 2 != 0 {
            return Err(ApiError::invalid("width and height must be even numbers between 64 and 1920"));
        }
        let fps = self.resolved_fps();
        if !(10..=60).contains(&fps) {
            return Err(ApiError::invalid("fps must be between 10 and 60"));
        }
        let duration_ms = self.resolved_duration_ms();
        if !(500..=30_000).contains(&duration_ms) {
            return Err(ApiError::invalid("durationMs must be between 500 and 30000"));
        }
        let total_frames = ((duration_ms as f64 / 1000.0) * fps as f64).ceil() as u64;
        if total_frames > 900 {
            return Err(ApiError::invalid("total frame count (duration * fps) must be <= 900"));
        }
        match self.resolved_format() {
            "mp4" | "webm" => {}
            _ => {
                return Err(ApiError::invalid("format must be 'mp4' or 'webm'"));
            }
        }
        Ok(())
    }
}

/// 内置 HTML 代码动画模板描述。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HtmlAnimationTemplate {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub html: String,
}

/// 视频滤镜调色预设风味。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoFilterPreset {
    #[default]
    None,
    /// 月光清冷青紫调色。
    Moonlight,
    /// 电影青橙高反差调色。
    Cinematic,
    /// 复古暖胶片色调。
    Vintage,
    /// 赛博霓虹高饱和冷光。
    Cyber,
    /// 艺术高对比黑白银盐。
    Bw,
}

impl VideoFilterPreset {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Moonlight,
        Self::Cinematic,
        Self::Vintage,
        Self::Cyber,
        Self::Bw,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "原色",
            Self::Moonlight => "月影青紫",
            Self::Cinematic => "电影青橙",
            Self::Vintage => "复古胶片",
            Self::Cyber => "赛博霓虹",
            Self::Bw => "黑白银盐",
        }
    }
}

/// 片段级调色与视觉特效参数（可被 FFmpeg 滤镜编译器直接安全编译）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoEffect {
    #[serde(default)]
    pub preset: VideoFilterPreset,
    /// 亮度偏移：-1.0 ..= 1.0（0.0 不变）
    #[serde(default)]
    pub brightness: f32,
    /// 对比度倍率：0.2 ..= 2.5（1.0 不变）
    #[serde(default = "default_one")]
    pub contrast: f32,
    /// 饱和度倍率：0.0 ..= 3.0（1.0 不变）
    #[serde(default = "default_one")]
    pub saturation: f32,
    /// 高斯模糊半径：0.0 ..= 12.0（0.0 关闭）
    #[serde(default)]
    pub blur: f32,
    /// 暗角强度：0.0 ..= 1.0（0.0 关闭）
    #[serde(default)]
    pub vignette: f32,
    /// 锐化强度：0.0 ..= 2.0（0.0 关闭）
    #[serde(default)]
    pub sharpen: f32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
}

fn default_one() -> f32 {
    1.0
}

impl Default for VideoEffect {
    fn default() -> Self {
        Self {
            preset: VideoFilterPreset::None,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
            vignette: 0.0,
            sharpen: 0.0,
            flip_h: false,
            flip_v: false,
        }
    }
}

impl VideoEffect {
    pub fn clamped(&self) -> Self {
        Self {
            preset: self.preset,
            brightness: self.brightness.clamp(-1.0, 1.0),
            contrast: self.contrast.clamp(0.2, 2.5),
            saturation: self.saturation.clamp(0.0, 3.0),
            blur: self.blur.clamp(0.0, 12.0),
            vignette: self.vignette.clamp(0.0, 1.0),
            sharpen: self.sharpen.clamp(0.0, 2.0),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.preset == VideoFilterPreset::None
            && self.brightness.abs() < 0.005
            && (self.contrast - 1.0).abs() < 0.005
            && (self.saturation - 1.0).abs() < 0.005
            && self.blur < 0.05
            && self.vignette < 0.01
            && self.sharpen < 0.01
            && !self.flip_h
            && !self.flip_v
    }
}

/// 片段间 FFmpeg `xfade` 转场类型。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoTransitionKind {
    #[default]
    None,
    Fade,
    Dissolve,
    WipeLeft,
    WipeRight,
    SlideUp,
    CircleOpen,
    ZoomIn,
}

impl VideoTransitionKind {
    pub const ALL: [Self; 8] = [
        Self::None,
        Self::Fade,
        Self::Dissolve,
        Self::WipeLeft,
        Self::WipeRight,
        Self::SlideUp,
        Self::CircleOpen,
        Self::ZoomIn,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "硬切",
            Self::Fade => "黑场淡化",
            Self::Dissolve => "柔光叠化",
            Self::WipeLeft => "向左擦除",
            Self::WipeRight => "向右擦除",
            Self::SlideUp => "上推切换",
            Self::CircleOpen => "光圈展开",
            Self::ZoomIn => "推镜切换",
        }
    }

    /// 映射到 FFmpeg `xfade` 滤镜支持的 `transition` 名称。
    pub const fn xfade_name(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Fade => Some("fadeblack"),
            Self::Dissolve => Some("dissolve"),
            Self::WipeLeft => Some("wipeleft"),
            Self::WipeRight => Some("wiperight"),
            Self::SlideUp => Some("slideup"),
            Self::CircleOpen => Some("circleopen"),
            Self::ZoomIn => Some("zoomin"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoTransition {
    pub kind: VideoTransitionKind,
    #[serde(default = "default_transition_ms")]
    pub duration_ms: u64,
}

fn default_transition_ms() -> u64 {
    500
}

impl Default for VideoTransition {
    fn default() -> Self {
        Self {
            kind: VideoTransitionKind::None,
            duration_ms: 500,
        }
    }
}

/// 静态图转视频片段时的 Ken Burns 运镜预设。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum KenBurnsMotion {
    #[default]
    None,
    ZoomIn,
    ZoomOut,
    PanLeft,
    PanRight,
}

impl KenBurnsMotion {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::PanLeft,
        Self::PanRight,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "静止",
            Self::ZoomIn => "缓慢推近",
            Self::ZoomOut => "缓慢拉远",
            Self::PanLeft => "向左横摇",
            Self::PanRight => "向右横摇",
        }
    }
}

/// 字幕 / 标题花字覆盖层（T1 字幕轨）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoTextOverlay {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    /// 归一化中心横坐标 0.0..=1.0（默认 0.5 居中）
    #[serde(default = "default_half")]
    pub x_ratio: f32,
    /// 归一化中心纵坐标 0.0..=1.0（默认 0.84 下方字幕位）
    #[serde(default = "default_subtitle_y")]
    pub y_ratio: f32,
    #[serde(default = "default_font_size")]
    pub font_size: u32,
    /// 十六进制颜色，例如 "#F4F2FF"
    #[serde(default = "default_text_color")]
    pub color: String,
    #[serde(default)]
    pub bg_color: Option<String>,
    /// 风格："title" | "subtitle" | "badge" | "kinetic"
    #[serde(default = "default_overlay_style")]
    pub style: String,
}

fn default_half() -> f32 {
    0.5
}
fn default_subtitle_y() -> f32 {
    0.84
}
fn default_font_size() -> u32 {
    44
}
fn default_text_color() -> String {
    "#F4F2FF".to_owned()
}
fn default_overlay_style() -> String {
    "subtitle".to_owned()
}

/// 独立音频 / BGM 轨道片段（A1 音轨）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoAudioClip {
    pub id: String,
    pub media_id: String,
    pub name: String,
    pub source_duration_ms: u64,
    /// 在时间线上的起始位置（毫秒）
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub in_ms: u64,
    pub out_ms: u64,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default)]
    pub fade_in_ms: u64,
    #[serde(default)]
    pub fade_out_ms: u64,
}

/// 画中画 / 贴纸轨的关键帧（V2 轨道动画节点）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PipKeyframe {
    pub time_ms: u64,
    pub x_norm: f32,
    pub y_norm: f32,
    pub scale: f32,
    pub opacity: f32,
}

/// 画中画 / 透明贴纸轨道片段（V2 叠加轨）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoPipClip {
    pub id: String,
    pub name: String,
    pub media_id: String,
    #[serde(default)]
    pub start_ms: u64,
    pub duration_ms: u64,
    #[serde(default = "default_half")]
    pub x_norm: f32,
    #[serde(default = "default_half")]
    pub y_norm: f32,
    #[serde(default = "default_pip_scale")]
    pub scale: f32,
    #[serde(default = "default_one")]
    pub opacity: f32,
    #[serde(default)]
    pub keyframes: Vec<PipKeyframe>,
}

fn default_pip_scale() -> f32 {
    0.35
}

/// 工程画幅与帧率规格（支持 16:9 横屏 / 9:16 竖屏 / 1:1 方形）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoCanvasSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for VideoCanvasSpec {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn generate_request_accepts_optional_count_and_rejects_unknown_fields() {
        let without: ImageGenerateRequest = serde_json::from_value(json!({
            "profileId": "p", "prompt": "x", "size": "1024x1024"
        }))
        .expect("count must be optional");
        assert_eq!(without.count, None);
        let with: ImageGenerateRequest = serde_json::from_value(json!({
            "profileId": "p", "prompt": "x", "size": "1024x1024", "count": 3
        }))
        .expect("count must parse");
        assert_eq!(with.count, Some(3));
        let unknown = serde_json::from_value::<ImageGenerateRequest>(json!({
            "profileId": "p", "prompt": "x", "size": "1024x1024", "unexpectedField": 1
        }));
        assert!(unknown.is_err());
    }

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
            count: None,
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

    #[test]
    fn danfang_overrides_are_partial_and_reject_unknown_fields() {
        let empty: DanfangOverrides = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, DanfangOverrides::default());

        let partial: DanfangOverrides = serde_json::from_value(json!({
            "width": 832, "height": 1216, "cfg": 5.5, "ipaOn": true, "seed": -1
        }))
        .unwrap();
        assert_eq!(partial.width, Some(832));
        assert_eq!(partial.height, Some(1216));
        assert_eq!(partial.cfg, Some(5.5));
        assert_eq!(partial.ipa_on, Some(true));
        assert_eq!(partial.seed, Some(-1));
        assert_eq!(partial.steps, None);

        // 字段名拼错必须报错：静默丢掉字段正是"参数传不进去却没人知道"那种断点。
        assert!(serde_json::from_value::<DanfangOverrides>(json!({"stepz": 20})).is_err());
    }

    #[test]
    fn danfang_overrides_serialize_back_to_camel_case() {
        let overrides = DanfangOverrides {
            ipa_on: Some(true),
            ipa_weight: Some(0.4),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&overrides).unwrap();
        assert_eq!(encoded["ipaOn"], true);
        assert_eq!(encoded["ipaWeight"], 0.4);
        assert!(encoded.get("ipa_on").is_none());
    }

    #[test]
    fn provider_slugs_round_trip_and_legacy_names_still_resolve() {
        for provider in Provider::ALL {
            assert_eq!(Provider::from_slug(provider.slug()), Some(provider));
            assert_eq!(
                serde_json::to_value(provider).unwrap(),
                json!(provider.slug())
            );
        }
        // 旧 profile 里的大写/空白写法不能因为加了枚举就失效
        assert_eq!(
            Provider::from_slug(" OpenAI-Compat "),
            Some(Provider::OpenAiCompat)
        );
        assert_eq!(Provider::from_slug("openai"), Some(Provider::OpenAi));
        assert_eq!(Provider::from_slug("comfyui"), None);
        assert!(!Provider::Google.uses_openai_images());
        assert!(Provider::OpenAiCompat.uses_openai_images());
    }

    #[test]
    fn tier_rank_puts_kilo_labels_and_pixel_counts_on_one_scale() {
        assert_eq!(tier_rank("2K"), Some(2.0));
        assert_eq!(tier_rank("2048"), Some(2.0));
        assert_eq!(tier_rank(" 4k "), Some(4.0));
        assert!(tier_rank("standard").is_none());
        assert!(tier_rank("0").is_none());
        assert!(tier_rank("").is_none());
    }

    #[test]
    fn size_for_only_rounds_down_and_never_spends_more_than_requested() {
        let capability: ModelCapability = serde_json::from_value(json!({
            "sizeTable": {
                "1:1": {"2K": "2048x2048", "3K": "3072x3072", "4K": "4096x4096"}
            }
        }))
        .unwrap();
        assert_eq!(capability.size_for("1:1", "3K").as_deref(), Some("3072x3072"));
        // 没有 5K 这一档：向下取到 4K，而不是报错，也绝不向上
        assert_eq!(capability.size_for("1:1", "5K").as_deref(), Some("4096x4096"));
        // 1K 已被官方移除：下面是第一档 2K，向上取就是偷偷多花钱 → 必须是 None
        assert_eq!(capability.size_for("1:1", "1K"), None);
        // 解析不出数值的老档位名落到最低档
        assert_eq!(capability.size_for("1:1", "standard").as_deref(), Some("2048x2048"));
        // 表里没有的比例不能拿别的比例顶上
        assert_eq!(capability.size_for("3:2", "2K"), None);
    }

    /// DashScope 的 "standard"、智谱的 "hd" 不是数值档位：这类表是「每个比例一个尺寸」，
    /// 不能因为档位名解析不出数值就当成「该清晰度不支持」—— 那会让配得上的请求发不出去。
    #[test]
    fn size_for_accepts_flat_tables_with_word_tier_names() {
        let capability: ModelCapability = serde_json::from_value(json!({
            "sizeTable": { "16:9": {"hd": "1728x960"} }
        }))
        .unwrap();
        assert_eq!(capability.size_for("16:9", "hd").as_deref(), Some("1728x960"));
        // 字面命中优先，没命中就取该比例唯一那档，绝不跨比例借值
        assert_eq!(capability.size_for("16:9", "standard").as_deref(), Some("1728x960"));
        assert_eq!(capability.size_for("9:16", "hd"), None);
    }

    #[test]
    fn video_generate_request_validates_bounds_and_frame_pairs() {
        let ok: VideoGenerateRequest = serde_json::from_value(json!({
            "profileId": "default",
            "prompt": "月光下的星海长镜头缓慢推近",
            "durationSeconds": 5,
            "aspectRatio": "16:9",
            "fps": 24
        }))
        .unwrap();
        assert!(ok.validate().is_ok());

        let half_frame: VideoGenerateRequest = serde_json::from_value(json!({
            "profileId": "default",
            "prompt": "test",
            "firstFrameJobId": "j1"
        }))
        .unwrap();
        assert!(half_frame.validate().is_err());

        let bad_dur: VideoGenerateRequest = serde_json::from_value(json!({
            "profileId": "default",
            "prompt": "test",
            "durationSeconds": 60
        }))
        .unwrap();
        assert!(bad_dur.validate().is_err());
    }

    #[test]
    fn html_animation_request_enforces_even_dimensions_and_frame_budget() {
        let ok: HtmlAnimationRenderRequest = serde_json::from_value(json!({
            "html": "<html><body><h1>Moonlight</h1></body></html>",
            "width": 1280,
            "height": 720,
            "fps": 30,
            "durationMs": 4000
        }))
        .unwrap();
        assert!(ok.validate().is_ok());

        let odd_width: HtmlAnimationRenderRequest = serde_json::from_value(json!({
            "html": "<div>x</div>",
            "width": 1281,
            "height": 720
        }))
        .unwrap();
        assert!(odd_width.validate().is_err());

        let too_many_frames: HtmlAnimationRenderRequest = serde_json::from_value(json!({
            "html": "<div>x</div>",
            "fps": 60,
            "durationMs": 20000
        }))
        .unwrap();
        assert!(too_many_frames.validate().is_err());
    }

    #[test]
    fn video_effect_defaults_to_identity_and_clamps_ranges() {
        let def = VideoEffect::default();
        assert!(def.is_identity());
        let extreme = VideoEffect {
            preset: VideoFilterPreset::Moonlight,
            brightness: 5.0,
            contrast: -2.0,
            saturation: 9.0,
            blur: 99.0,
            vignette: 4.0,
            sharpen: 8.0,
            flip_h: true,
            flip_v: false,
        }
        .clamped();
        assert!(!extreme.is_identity());
        assert_eq!(extreme.brightness, 1.0);
        assert_eq!(extreme.contrast, 0.2);
        assert_eq!(extreme.saturation, 3.0);
        assert_eq!(extreme.blur, 12.0);
        assert_eq!(extreme.vignette, 1.0);
        assert_eq!(extreme.sharpen, 2.0);
    }
}

