//! Google / DashScope / xAI / Seedream / 智谱 五家的图生图适配器。
//!
//! 移植自 dsh-image-gen 0.8.5 `lib/index.js`（Apache-2.0, Copyright (c) 2026 shanliuling），
//! 按行号逐字段照搬而不是照上游文档重写 —— 这五家的坑全长在字段上：
//! DashScope 的尺寸用 `*` 连接、xAI 根本没有 size 只认 aspect_ratio + resolution、
//! Ark 的 `background` 只要出现在生成请求里就一定 400。文档看不出来，只有能跑的代码里有。

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use studio_api::{
    ApiError, ApiErrorCode, ImageEditRequest, ImageGenerateRequest, ImageInput, ModelCapability,
    OutputFormat, Provider, size_for_in,
};

use crate::{
    GeneratedImage, ImageProviderContext, MAX_IMAGE_BYTES, image_http_client, merge_extra_body,
    provider_endpoint, read_limited, read_provider_image_with, validate_output_format,
    validate_provider_image,
};

/// Google 的 10 档比例（dsh-image-gen lib/index.js:9580-9590）。
/// 它是唯一「比例不来自尺寸表」的一家：上游只要比例 + 清晰度。
const GOOGLE_RATIOS: &[&str] = &[
    "1:1", "3:2", "2:3", "4:3", "3:4", "4:5", "5:4", "16:9", "9:16", "21:9",
];

/// xAI 认的比例（lib/index.js:9123-9139）。`auto` 单独处理成「不发这个字段」。
const XAI_RATIOS: &[&str] = &[
    "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "2:1", "1:2", "19.5:9", "9:19.5",
    "20:9", "9:20", "21:9", "5:2",
];

/// 用户在 `size` 里能表达的三种意图。
enum SizeRequest {
    Auto,
    Ratio(String),
    Pixels(u32, u32),
}

fn parse_size_request(size: &str) -> Result<SizeRequest, ApiError> {
    let trimmed = size.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(SizeRequest::Auto);
    }
    if trimmed.contains(':') {
        return Ok(SizeRequest::Ratio(trimmed.to_owned()));
    }
    match studio_api::parse_dimensions(trimmed)? {
        Some((width, height)) => Ok(SizeRequest::Pixels(width, height)),
        None => Ok(SizeRequest::Auto),
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    a.max(1)
}

/// 像素尺寸还原成比例（照 lib/index.js:9149-9156 的辗转相除）。
fn ratio_from_pixels(width: u32, height: u32) -> String {
    let divisor = gcd(width, height);
    format!("{}:{}", width / divisor, height / divisor)
}

/// 取用户真正填了的档位：空串与界面占位值 `__default__` 都不算填。
fn tier_of(quality: Option<&str>) -> Option<&str> {
    quality
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "__default__")
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ApiErrorCode::InvalidRequest,
        message: message.into(),
        retryable: false,
    }
}

fn unsupported(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ApiErrorCode::UnsupportedCapability,
        message: message.into(),
        retryable: false,
    }
}

fn row(ratio: &str, tiers: &[(&str, &str)]) -> (String, BTreeMap<String, String>) {
    (
        ratio.to_owned(),
        tiers
            .iter()
            .map(|(tier, size)| ((*tier).to_owned(), (*size).to_owned()))
            .collect(),
    )
}

/// 上游官方尺寸表（照 lib/index.js:9500-9561）。
///
/// 内置一份的意义：profile 没配 sizeTable 时请求也能出去 ——
/// 「配得上、发不出去」正是这次要治的病；profile 配了就以 profile 为准（见 [effective_table]）。
fn builtin_size_table(provider: Provider) -> BTreeMap<String, BTreeMap<String, String>> {
    match provider {
        Provider::Seedream => [
            row("1:1", &[("2K", "2048x2048"), ("3K", "3072x3072"), ("4K", "4096x4096")]),
            row("4:3", &[("2K", "2304x1728"), ("3K", "3456x2592"), ("4K", "4704x3520")]),
            row("3:4", &[("2K", "1728x2304"), ("3K", "2592x3456"), ("4K", "3520x4704")]),
            row("16:9", &[("2K", "2848x1600"), ("3K", "4096x2304"), ("4K", "5504x3040")]),
            row("9:16", &[("2K", "1600x2848"), ("3K", "2304x4096"), ("4K", "3040x5504")]),
            row("3:2", &[("2K", "2496x1664"), ("3K", "3744x2496"), ("4K", "4992x3328")]),
            row("2:3", &[("2K", "1664x2496"), ("3K", "2496x3744"), ("4K", "3328x4992")]),
            row("21:9", &[("2K", "3136x1344"), ("3K", "4704x2016"), ("4K", "6240x2656")]),
        ]
        .into_iter()
        .collect(),
        Provider::DashScope => [
            row("1:1", &[("standard", "1024x1024")]),
            row("3:2", &[("standard", "1536x1024")]),
            row("2:3", &[("standard", "1024x1536")]),
            row("4:3", &[("standard", "1152x864")]),
            row("3:4", &[("standard", "864x1152")]),
            row("16:9", &[("standard", "1664x928")]),
            row("9:16", &[("standard", "928x1664")]),
        ]
        .into_iter()
        .collect(),
        Provider::Zhipu => [
            row("1:1", &[("hd", "1280x1280")]),
            row("3:2", &[("hd", "1568x1056")]),
            row("2:3", &[("hd", "1056x1568")]),
            row("4:3", &[("hd", "1472x1088")]),
            row("3:4", &[("hd", "1088x1472")]),
            row("16:9", &[("hd", "1728x960")]),
            row("9:16", &[("hd", "960x1728")]),
        ]
        .into_iter()
        .collect(),
        _ => BTreeMap::new(),
    }
}

fn effective_table(
    capability: &ModelCapability,
    provider: Provider,
) -> BTreeMap<String, BTreeMap<String, String>> {
    if !capability.size_table.is_empty() {
        return capability.size_table.clone();
    }
    builtin_size_table(provider)
}

/// 表里求尺寸，求不到就说清楚是「比例没有」还是「档位太高」。
/// 静默换一个尺寸比报错更坏：用户会以为是自己写错了提示词。
fn lookup_size(
    table: &BTreeMap<String, BTreeMap<String, String>>,
    ratio: &str,
    tier: &str,
) -> Result<String, ApiError> {
    let Some(tiers) = table.get(ratio) else {
        return Err(unsupported(format!(
            "该通道不支持 {ratio} 比例（可选：{}）",
            table.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    };
    if let Some(size) = size_for_in(table, ratio, tier) {
        return Ok(size);
    }
    let mut available = tiers.keys().cloned().collect::<Vec<_>>();
    available.sort_by(|left, right| {
        studio_api::tier_rank(left)
            .unwrap_or(0.0)
            .total_cmp(&studio_api::tier_rank(right).unwrap_or(0.0))
    });
    Err(unsupported(format!(
        "{ratio} 比例不支持 {tier} 清晰度（可用档位：{}），请降低清晰度或更换比例",
        available.join(" / ")
    )))
}

fn expected_format(format: Option<OutputFormat>) -> Option<OutputFormat> {
    format.filter(|value| *value != OutputFormat::Gif)
}

fn data_url(image: &ImageInput) -> String {
    format!("data:{};base64,{}", image.media_type, BASE64.encode(&image.bytes))
}

async fn ensure_success(response: reqwest::Response, provider: Provider) -> Result<reqwest::Response, ApiError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status();
    let code = if status.as_u16() == 429 {
        ApiErrorCode::RateLimited
    } else {
        ApiErrorCode::UpstreamError
    };
    Err(ApiError {
        code,
        message: format!(
            "{} 返回 HTTP {}",
            provider.display_name(),
            status.as_u16()
        ),
        retryable: status.is_server_error() || status.as_u16() == 429,
    })
}

/// 五家的分派入口。`Provider::uses_openai_images()` 为真的两家不走这里。
pub(crate) async fn generate(
    provider: Provider,
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    match provider {
        Provider::Google => generate_google(request, context).await,
        Provider::DashScope => generate_dashscope(request, context).await,
        Provider::Xai => generate_xai(request, context).await,
        Provider::Seedream => generate_seedream(request, context).await,
        Provider::Zhipu => generate_zhipu(request, context).await,
        // 分派在调用方已经排除了这两家；真走到这里说明分派写错了，要说出来而不是静默。
        Provider::OpenAi | Provider::OpenAiCompat => Err(ApiError {
            code: ApiErrorCode::InternalError,
            message: "OpenAI 形状的通道不该走适配器分派".into(),
            retryable: false,
        }),
    }
}

pub(crate) async fn edit(
    provider: Provider,
    request: &ImageEditRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    match provider {
        Provider::Google => edit_google(request, context).await,
        Provider::DashScope => edit_dashscope(request, context).await,
        Provider::Xai => edit_xai(request, context).await,
        Provider::Seedream => edit_seedream(request, context).await,
        // 上游没有编辑端点：在 image_provider_context 就被拦了，这里兜一层。
        Provider::Zhipu => Err(unsupported(format!(
            "{} 没有图像编辑能力，请改用文生图或换其他通道",
            provider.display_name()
        ))),
        Provider::OpenAi | Provider::OpenAiCompat => Err(ApiError {
            code: ApiErrorCode::InternalError,
            message: "OpenAI 形状的通道不该走适配器分派".into(),
            retryable: false,
        }),
    }
}
// ───────────────────────────── Google ─────────────────────────────

/// 端点：用户可能填 `.../v1beta`，也可能填整条 `.../v1beta/interactions`。
/// 两种都认 —— 否则「填短了 404、填长了也 404」就只剩猜了。
fn google_endpoint(base: &reqwest::Url) -> reqwest::Url {
    let path = base.path().trim_end_matches('/');
    let mut url = base.clone();
    if path.ends_with("/interactions") {
        url.set_path(path);
    } else {
        url.set_path(&format!("{path}/interactions"));
    }
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// Google 只要比例 + 清晰度，没有像素尺寸概念。
/// 默认 1:1 / 1K 取自上游工作台的默认值（lib/index.js:9598）；
/// 显式下发而不是省略，是因为省略时尺寸由上游挑，出图就不可复现了。
fn google_shape(size: &str, tier: Option<&str>) -> Result<(String, String), ApiError> {
    let ratio = match parse_size_request(size)? {
        SizeRequest::Auto => "1:1".to_owned(),
        SizeRequest::Ratio(ratio) => ratio,
        SizeRequest::Pixels(width, height) => ratio_from_pixels(width, height),
    };
    if !GOOGLE_RATIOS.contains(&ratio.as_str()) {
        return Err(unsupported(format!(
            "Google 不支持 {ratio} 比例（可选：{}）",
            GOOGLE_RATIOS.join(", ")
        )));
    }
    let image_size = tier.unwrap_or("1K").trim().to_ascii_uppercase();
    if !matches!(image_size.as_str(), "1K" | "2K" | "4K") {
        return Err(unsupported(format!(
            "Google 只支持 1K/2K/4K 清晰度，收到 {image_size}"
        )));
    }
    Ok((ratio, image_size))
}

fn google_content_block(image: &ImageInput) -> Value {
    json!({
        "type": "image",
        "mime_type": image.media_type,
        "data": BASE64.encode(&image.bytes),
    })
}

/// 参考图与提示词拼成一条 interaction input。
/// 多图时每张前面插一句「图 N (Image N):」（照 lib/index.js:7371-7381）——
/// 上游没有单独的图注字段，不带这个前缀，模型分不清「第一张」「第二张」指谁。
fn google_edit_input(request: &ImageEditRequest) -> Vec<Value> {
    let mut blocks = Vec::new();
    if request.images.len() == 1 {
        blocks.push(google_content_block(&request.images[0]));
    } else {
        for (index, image) in request.images.iter().enumerate() {
            blocks.push(json!({
                "type": "text",
                "text": format!("图 {} (Image {}):", index + 1, index + 1),
            }));
            blocks.push(google_content_block(image));
        }
    }
    blocks.push(json!({ "type": "text", "text": request.metadata.prompt }));
    blocks
}

async fn generate_google(
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let (ratio, image_size) = google_shape(&request.size, tier_of(request.quality.as_deref()))?;
    let format = expected_format(request.output_format);
    if let Some(format) = format {
        validate_output_format(&context.capability, format)?;
    }
    let body = json!({
        "model": context.model,
        "input": request.prompt,
        "response_format": {
            "type": "image",
            // 不给就按 jpeg 要：这是上游的默认请求类型（lib/index.js:7353）。
            "mime_type": format.as_ref().map(OutputFormat::mime_type).unwrap_or("image/jpeg"),
            "aspect_ratio": ratio,
            "image_size": image_size,
        },
    });
    let client = image_http_client()?;
    let response = client
        .post(google_endpoint(&context.base_url))
        // 刻意不用 Bearer：Google 这条路径认 x-goog-api-key（lib/index.js:7397）。
        .header("x-goog-api-key", &context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_google_image(response, format).await
}

async fn edit_google(
    request: &ImageEditRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let metadata = &request.metadata;
    let (ratio, image_size) = google_shape(
        metadata.size.as_deref().unwrap_or("auto"),
        tier_of(metadata.quality.as_deref()),
    )?;
    let format = expected_format(metadata.output_format);
    if let Some(format) = format {
        validate_output_format(&context.capability, format)?;
    }
    let body = json!({
        "model": context.model,
        "input": google_edit_input(request),
        "response_format": {
            "type": "image",
            "mime_type": format.as_ref().map(OutputFormat::mime_type).unwrap_or("image/jpeg"),
            "aspect_ratio": ratio,
            "image_size": image_size,
        },
    });
    let client = image_http_client()?;
    let response = client
        .post(google_endpoint(&context.base_url))
        .header("x-goog-api-key", &context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_google_image(response, format).await
}

/// Google 的响应不是 OpenAI 的 `data[]`：图可能在 `output_image`，
/// 也可能埋在 `steps[]` 里 `type == "model_output"` 的 content 中（lib/index.js:7429-7443）。
/// 两处都要看 —— 只认一处，换模型时就会忽然「返回里没有图」。
async fn read_google_image(
    response: reqwest::Response,
    format: Option<OutputFormat>,
) -> Result<GeneratedImage, ApiError> {
    let response = ensure_success(response, Provider::Google).await?;
    let body = read_limited(response, crate::MAX_PROVIDER_JSON_BYTES).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Google 返回了无法解析的 JSON".into(),
        retryable: false,
    })?;
    let encoded = google_image_data(&value).ok_or_else(|| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Google 的响应里没有图片".into(),
        retryable: false,
    })?;
    if encoded.len() > MAX_IMAGE_BYTES.saturating_mul(4) / 3 + 8 {
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Google 返回的图片超过 64 MiB".into(),
            retryable: false,
        });
    }
    let bytes = BASE64.decode(encoded).map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Google 返回的图片数据不是合法 base64".into(),
        retryable: false,
    })?;
    validate_provider_image(bytes, format, None)
}

fn google_image_data(value: &Value) -> Option<&str> {
    fn content_data(content: &Value, requires_type: bool) -> Option<&str> {
        let object = content.as_object()?;
        if requires_type && object.get("type").and_then(Value::as_str) != Some("image") {
            return None;
        }
        object.get("data").and_then(Value::as_str)
    }
    if let Some(direct) = value.get("output_image").and_then(|item| content_data(item, false)) {
        return Some(direct);
    }
    for step in value.get("steps").and_then(Value::as_array)? {
        if step.get("type").and_then(Value::as_str) != Some("model_output") {
            continue;
        }
        let Some(contents) = step.get("content").and_then(Value::as_array) else {
            continue;
        };
        for content in contents {
            if let Some(data) = content_data(content, true) {
                return Some(data);
            }
        }
    }
    None
}

// ──────────────────────────── DashScope ────────────────────────────

/// DashScope 的图生图不在 `/images/*` 下，而是多模态生成接口（lib/index.js:7306）。
fn dashscope_endpoint(base: &reqwest::Url) -> reqwest::Url {
    let mut url = base.clone();
    url.set_path(&format!(
        "{}/services/aigc/multimodal-generation/generation",
        base.path().trim_end_matches('/')
    ));
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// 尺寸形态是 `WIDTH*HEIGHT`（星号，不是 x）。写成 x 上游当成无法解析的尺寸。
fn dashscope_size(
    size: &str,
    tier: Option<&str>,
    capability: &ModelCapability,
) -> Result<String, ApiError> {
    let table = effective_table(capability, Provider::DashScope);
    let pixels = match parse_size_request(size)? {
        SizeRequest::Pixels(width, height) => format!("{width}x{height}"),
        SizeRequest::Ratio(ratio) => lookup_size(&table, &ratio, tier.unwrap_or("standard"))?,
        SizeRequest::Auto => "1024x1024".to_owned(),
    };
    Ok(pixels.replace('x', "*"))
}

async fn generate_dashscope(
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let size =
        dashscope_size(&request.size, tier_of(request.quality.as_deref()), &context.capability)?;
    let body = json!({
        "model": context.model,
        "input": { "messages": [{
            "role": "user",
            "content": [{ "text": request.prompt }],
        }] },
        "parameters": { "size": size },
    });
    post_dashscope(body, context).await
}

async fn edit_dashscope(
    request: &ImageEditRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    // 上游硬上限就是 3 张：多给不是「尽量用前 3 张」，而是整条请求失败。
    // 所以这里明确说要减几张，而不是悄悄截断 —— 截断会让人以为第 4 张也参与了。
    if request.images.len() > 3 {
        return Err(unsupported(format!(
            "DashScope（通义万相）图生图最多 3 张参考图，当前选了 {} 张，请减少后重试",
            request.images.len()
        )));
    }
    let metadata = &request.metadata;
    let size = dashscope_size(
        metadata.size.as_deref().unwrap_or("auto"),
        tier_of(metadata.quality.as_deref()),
        &context.capability,
    )?;
    let mut content = request
        .images
        .iter()
        .map(|image| json!({ "image": data_url(image) }))
        .collect::<Vec<_>>();
    content.push(json!({ "text": metadata.prompt }));
    let body = json!({
        "model": context.model,
        "input": { "messages": [{ "role": "user", "content": content }] },
        "parameters": {
            // 编辑必须开 prompt_extend：关掉时上游按字面执行，
            // 「把背景换成海边」这类指令会得到一张几乎没变的图（lib/index.js:7287）。
            "prompt_extend": true,
            "size": size,
        },
    });
    post_dashscope(body, context).await
}

async fn post_dashscope(
    body: Value,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let client = image_http_client()?;
    let response = client
        .post(dashscope_endpoint(&context.base_url))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    let response = ensure_success(response, Provider::DashScope).await?;
    let body = read_limited(response, crate::MAX_PROVIDER_JSON_BYTES).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "DashScope 返回了无法解析的 JSON".into(),
        retryable: false,
    })?;
    // 图在 output.choices[0].message.content[].image 里，而且是个 URL（lib/index.js:7324-7332）。
    let location = dashscope_image_url(&value).ok_or_else(|| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "DashScope 的响应里没有图片地址".into(),
        retryable: false,
    })?;
    let bytes = download_image(&client, location).await?;
    validate_provider_image(bytes, None, None)
}

fn dashscope_image_url(value: &Value) -> Option<&str> {
    let contents = value
        .get("output")?
        .get("choices")?
        .as_array()?
        .first()?
        .get("message")?
        .get("content")?
        .as_array()?;
    for item in contents {
        for key in ["image", "image_url", "url"] {
            if let Some(found) = item.get(key).and_then(Value::as_str) {
                if !found.is_empty() {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// 下载上游给回的成品图。
/// 这里不做同源要求（DashScope 的图在 OSS 域名上），但要求 HTTPS 或回环、
/// 且 URL 里不许带凭据 —— 否则一条被改过的响应就能把服务端当跳板。
async fn download_image(client: &reqwest::Client, location: &str) -> Result<Vec<u8>, ApiError> {
    if location.len() > 2048 {
        return Err(invalid("上游返回的图片地址超过 2048 字符"));
    }
    let url = reqwest::Url::parse(location).map_err(|_| invalid("上游返回的图片地址不合法"))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(invalid("上游返回的图片地址带有凭据或片段"));
    }
    if !crate::provider_url_may_receive_key(&url) {
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "上游返回的图片地址既不是 HTTPS 也不是回环地址".into(),
            retryable: false,
        });
    }
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    if !response.status().is_success() {
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: format!("下载成品图返回 HTTP {}", response.status().as_u16()),
            retryable: response.status().is_server_error(),
        });
    }
    read_limited(response, MAX_IMAGE_BYTES).await
}

// ─────────────────────────────── xAI ───────────────────────────────

/// xAI 没有 size 这个字段：只认 `aspect_ratio` + `resolution`（lib/index.js:9163-9166）。
/// 分辨率是小写的 `1k` / `2k`，大写会被上游拒掉。
fn xai_shape(
    size: &str,
    tier: Option<&str>,
) -> Result<(Option<String>, Option<String>), ApiError> {
    let ratio = match parse_size_request(size)? {
        SizeRequest::Auto => None,
        // 像素尺寸用 gcd 还原成比例：上游没有像素概念，直接发像素串它不认；
        // 而随手四舍五入成「最接近的比例」会改画幅，所以只接受能整除的。
        SizeRequest::Pixels(width, height) => Some(ratio_from_pixels(width, height)),
        SizeRequest::Ratio(ratio) => Some(ratio),
    };
    if let Some(ratio) = &ratio {
        if !XAI_RATIOS.contains(&ratio.as_str()) {
            return Err(unsupported(format!(
                "xAI 不支持 {ratio} 比例（可选：{}）；像素尺寸必须能整除成这些比例之一",
                XAI_RATIOS.join(", ")
            )));
        }
    }
    let resolution = match tier {
        None => None,
        Some(value) => {
            let normalized = value.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "1k" | "2k") {
                return Err(unsupported(format!("xAI 只支持 1K/2K 清晰度，收到 {value}")));
            }
            Some(normalized)
        }
    };
    Ok((ratio, resolution))
}

fn apply_xai_shape(body: &mut Value, ratio: Option<String>, resolution: Option<String>) {
    if let Some(ratio) = ratio {
        body["aspect_ratio"] = json!(ratio);
    }
    if let Some(resolution) = resolution {
        body["resolution"] = json!(resolution);
    }
}

async fn generate_xai(
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let (ratio, resolution) = xai_shape(&request.size, tier_of(request.quality.as_deref()))?;
    let mut body = json!({ "model": context.model, "prompt": request.prompt });
    apply_xai_shape(&mut body, ratio, resolution);
    let client = image_http_client()?;
    let response = client
        .post(provider_endpoint(&context.base_url, "generations"))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_provider_image_with(
        response,
        &client,
        &context.base_url,
        expected_format(request.output_format),
        None,
        true,
    )
    .await
}

async fn edit_xai(
    request: &ImageEditRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let metadata = &request.metadata;
    let (ratio, resolution) = xai_shape(
        metadata.size.as_deref().unwrap_or("auto"),
        tier_of(metadata.quality.as_deref()),
    )?;
    // 编辑走 JSON，不是 multipart（lib/index.js:7994-8014）。
    // 单图发 image、多图发 images —— 和 multipart 那边是同一条规矩的另一半。
    let references = request
        .images
        .iter()
        .map(|image| json!({ "type": "image_url", "url": data_url(image) }))
        .collect::<Vec<_>>();
    let mut body = json!({ "model": context.model, "prompt": metadata.prompt });
    if references.len() == 1 {
        body["image"] = references[0].clone();
    } else {
        body["images"] = json!(references);
    }
    apply_xai_shape(&mut body, ratio, resolution);
    let client = image_http_client()?;
    let response = client
        .post(provider_endpoint(&context.base_url, "edits"))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_provider_image_with(
        response,
        &client,
        &context.base_url,
        expected_format(metadata.output_format),
        None,
        true,
    )
    .await
}
// ───────────────────────────── Seedream ─────────────────────────────

/// Ark 的尺寸表按比例 + 档位给；`auto` 时直接发档位标签本身（`2K`）——
/// 上游认这几个标签，而「auto 时随便挑个像素」等于替用户改了尺寸（lib/index.js:9614）。
fn seedream_size(
    size: &str,
    tier: Option<&str>,
    capability: &ModelCapability,
) -> Result<String, ApiError> {
    let table = effective_table(capability, Provider::Seedream);
    match parse_size_request(size)? {
        SizeRequest::Pixels(width, height) => Ok(format!("{width}x{height}")),
        SizeRequest::Ratio(ratio) => lookup_size(&table, &ratio, tier.unwrap_or("2K")),
        SizeRequest::Auto => Ok(tier.unwrap_or("2K").to_owned()),
    }
}

/// Ark 的输出控制（lib/index.js:5747-5754）。
///
/// 三件事各有理由，不是三个开关：
/// - `output_format` 默认 jpeg：Ark 的默认就是 jpeg，而 jpeg 有损、丢 alpha；
/// - 要透明背景时必须同时改成 png，否则拿到的是一张「透明的黑影」；
/// - `background` 只允许出现在「编辑 + 恰好一张参考图」的请求里 ——
///   生成端带上它上游直接 400（`transparent background requires exactly one input image`）。
fn seedream_output_body(
    capability: &ModelCapability,
    extras: &serde_json::Map<String, Value>,
    requested: Option<OutputFormat>,
    allow_background: bool,
) -> Result<Value, ApiError> {
    let transparent = extras
        .get("background")
        .and_then(Value::as_str)
        .is_some_and(|value| value.eq_ignore_ascii_case("transparent"));
    let output_format = if transparent {
        "png".to_owned()
    } else {
        match requested {
            None => "jpeg".to_owned(),
            Some(OutputFormat::Png) => "png".to_owned(),
            Some(OutputFormat::Jpeg) => "jpeg".to_owned(),
            Some(other) => {
                return Err(unsupported(format!(
                    "Seedream 只支持 png/jpeg 输出，收到 {}",
                    other.as_str()
                )));
            }
        }
    };
    let mut body = json!({ "output_format": output_format });
    if transparent && allow_background {
        body["background"] = json!("transparent");
    }
    // 把配置里剩下的透传项合并进来（watermark 等）。background 已被上面接管，跳过。
    for (key, value) in extras {
        if key == "background" {
            continue;
        }
        body[key] = value.clone();
    }
    let _ = capability;
    Ok(body)
}

fn seedream_extras(
    capability: &ModelCapability,
    request_extra: Option<&Value>,
) -> Result<serde_json::Map<String, Value>, ApiError> {
    let mut extras = json!({});
    merge_extra_body(&mut extras, capability.extra_body.as_ref(), request_extra)?;
    Ok(extras.as_object().cloned().unwrap_or_default())
}

async fn generate_seedream(
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let size = seedream_size(
        &request.size,
        tier_of(request.quality.as_deref()),
        &context.capability,
    )?;
    if let Some(format) = request.output_format {
        validate_output_format(&context.capability, format)?;
    }
    let extras = seedream_extras(&context.capability, request.extra_body.as_ref())?;
    let mut body = json!({ "model": context.model, "prompt": request.prompt, "size": size });
    let output = seedream_output_body(
        &context.capability,
        &extras,
        request.output_format,
        // 生成端永远不给 background：Ark 对「无输入图 + transparent」是直接 400。
        false,
    )?;
    if let Some(object) = output.as_object() {
        for (key, value) in object {
            body[key] = value.clone();
        }
    }
    // 要 base64 而不是 url：Ark 把 url 放在自己的对象存储域名上，
    // 多一次跨源下载只会多一个失败点。编辑端本来就用 b64（lib/index.js:8225）。
    body["response_format"] = json!("b64_json");
    post_seedream(body, context, expected_format(request.output_format)).await
}

async fn edit_seedream(
    request: &ImageEditRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let metadata = &request.metadata;
    let size = seedream_size(
        metadata.size.as_deref().unwrap_or("auto"),
        tier_of(metadata.quality.as_deref()),
        &context.capability,
    )?;
    let extras = seedream_extras(&context.capability, metadata.extra_body.as_ref())?;
    // 没有 edits 端点：编辑也打 /images/generations，靠 image[] 区分（lib/index.js:8210）。
    let images = request
        .images
        .iter()
        .map(data_url)
        .collect::<Vec<_>>();
    let mut body = json!({
        "model": context.model,
        "prompt": metadata.prompt,
        "image": images,
        "size": size,
    });
    let output = seedream_output_body(
        &context.capability,
        &extras,
        metadata.output_format,
        // 透明背景只在「恰好一张参考图」时合法，多图带上去整条请求会被拒。
        request.images.len() == 1,
    )?;
    if let Some(object) = output.as_object() {
        for (key, value) in object {
            body[key] = value.clone();
        }
    }
    body["response_format"] = json!("b64_json");
    post_seedream(body, context, expected_format(metadata.output_format)).await
}

async fn post_seedream(
    body: Value,
    context: &ImageProviderContext,
    format: Option<OutputFormat>,
) -> Result<GeneratedImage, ApiError> {
    let client = image_http_client()?;
    let response = client
        .post(provider_endpoint(&context.base_url, "generations"))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_provider_image_with(response, &client, &context.base_url, format, None, true).await
}

// ────────────────────────────── 智谱 ──────────────────────────────

/// 智谱是 OpenAI Images 形状，但尺寸只认 `WIDTHxHEIGHT` 且质量只有 `hd`。
fn zhipu_size(
    size: &str,
    tier: Option<&str>,
    capability: &ModelCapability,
) -> Result<String, ApiError> {
    let table = effective_table(capability, Provider::Zhipu);
    match parse_size_request(size)? {
        SizeRequest::Pixels(width, height) => Ok(format!("{width}x{height}")),
        SizeRequest::Ratio(ratio) => lookup_size(&table, &ratio, tier.unwrap_or("hd")),
        SizeRequest::Auto => Ok("1280x1280".to_owned()),
    }
}

async fn generate_zhipu(
    request: &ImageGenerateRequest,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let size = zhipu_size(
        &request.size,
        tier_of(request.quality.as_deref()),
        &context.capability,
    )?;
    let mut body = json!({
        "model": context.model,
        "prompt": request.prompt,
        "size": size,
        // 上游只有 hd 一档；不传时它会用更低的默认档，出图会糊一档。
        "quality": "hd",
    });
    merge_extra_body(
        &mut body,
        context.capability.extra_body.as_ref(),
        request.extra_body.as_ref(),
    )?;
    let client = image_http_client()?;
    let response = client
        .post(provider_endpoint(&context.base_url, "generations"))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_provider_image_with(
        response,
        &client,
        &context.base_url,
        expected_format(request.output_format),
        None,
        true,
    )
    .await
}