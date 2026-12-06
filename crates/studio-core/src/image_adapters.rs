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
#[derive(Debug)]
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

/// 模型不在渠道能力表里时的兜底能力。
///
/// 为什么需要它：dsh-image-gen 从不要求「每个模型都得先登记能力」，
/// 它拿模型字符串直接用。我们照搬了「能力表」这个设施，却把它变成了准入证 ——
/// 界面新建渠道只填模型名时，出图必然失败在查表那一行。
///
/// 兜底语义：**尽量不限制，让上游去判**。
/// - 尺寸：用该家的内置官方表（有就填，没有就空 —— 空表示不预校验）
/// - 质量：该家支持的档位
/// - 编辑：除智谱（上游确实没有编辑端点）外都给 true
/// - GIF：只有 openai / openai-compat 这两家真能出（其余置 false，免得给出做不到的承诺）
///
/// ★ 这不是「猜」，是「不代替上游做决定」。猜是编造一个具体像素值，
///   这里恰恰相反：不知道就给空，让请求带着用户原本的参数出去。
pub fn builtin_capability(provider: Provider) -> ModelCapability {
    let size_table = builtin_size_table(provider);
    let sizes: Vec<String> = size_table.keys().cloned().collect();
    let qualities: Vec<String> = {
        let mut collected: Vec<String> = Vec::new();
        for tiers in size_table.values() {
            for tier in tiers.keys() {
                if !collected.contains(tier) {
                    collected.push(tier.clone());
                }
            }
        }
        collected
    };
    ModelCapability {
        sizes,
        size_table,
        // 上游对自由尺寸的支持各不相同（openai 收任意 WxH、xai 完全不收）。
        // 这里给 false：不允许「随便填一个像素」，但仍然接受比例档位。
        supports_custom_size: false,
        qualities,
        output_formats: vec!["png".into()],
        gif_support: matches!(provider, Provider::OpenAi | Provider::OpenAiCompat),
        edit_support: provider != Provider::Zhipu,
        // 兜底不指定编辑格式：None = 标准 multipart，跟没配置时的默认一致。
        edit_format: None,
        extra_body: None,
    }
}

/// 判定模型能力是否为「未配置任何字段的空壳」。
pub fn is_empty_capability(cap: &ModelCapability) -> bool {
    cap.sizes.is_empty()
        && cap.size_table.is_empty()
        && cap.qualities.is_empty()
        && cap.output_formats.is_empty()
        && !cap.supports_custom_size
        && !cap.gif_support
        && !cap.edit_support
        && cap.edit_format.is_none()
        && cap.extra_body.is_none()
}

fn default_output_formats(gif_support: bool) -> Vec<String> {
    if gif_support {
        vec!["png".into(), "jpeg".into(), "webp".into(), "gif".into()]
    } else {
        vec!["png".into(), "jpeg".into(), "webp".into()]
    }
}

fn rows_to_size_table(
    rows: &crate::capability_tables::Rows,
) -> BTreeMap<String, BTreeMap<String, String>> {
    rows.iter()
        .map(|(ratio, tiers)| {
            (
                (*ratio).to_owned(),
                tiers
                    .iter()
                    .map(|(tier, size)| ((*tier).to_owned(), (*size).to_owned()))
                    .collect(),
            )
        })
        .collect()
}

fn is_legacy_openai_image_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower == "dall-e-2"
        || lower == "dall-e-3"
        || lower.starts_with("dall-e-2-")
        || lower.starts_with("dall-e-3-")
}

fn collect_sizes_with_pixels(
    rows: &crate::capability_tables::Rows,
    include_auto: bool,
) -> Vec<String> {
    let mut sizes = Vec::new();
    if include_auto {
        sizes.push("auto".to_owned());
    }
    for (ratio, _) in rows.iter() {
        let ratio = (*ratio).to_owned();
        if !sizes.contains(&ratio) {
            sizes.push(ratio);
        }
    }
    for (_, tiers) in rows.iter() {
        for (_, pixels) in tiers.iter() {
            let pixels = (*pixels).to_owned();
            if !sizes.contains(&pixels) {
                sizes.push(pixels);
            }
        }
    }
    sizes
}

fn recommended_google_size_table() -> BTreeMap<String, BTreeMap<String, String>> {
    [
        row("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048"), ("4K", "4096x4096")]),
        row("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536"), ("4K", "4608x3072")]),
        row("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304"), ("4K", "3072x4608")]),
        row("4:3", &[("1K", "1280x960"), ("2K", "2048x1536"), ("4K", "4096x3072")]),
        row("3:4", &[("1K", "960x1280"), ("2K", "1536x2048"), ("4K", "3072x4096")]),
        row("4:5", &[("1K", "1024x1280"), ("2K", "2048x2560"), ("4K", "3200x4000")]),
        row("5:4", &[("1K", "1280x1024"), ("2K", "2560x2048"), ("4K", "4000x3200")]),
        row("16:9", &[("1K", "1536x864"), ("2K", "2048x1152"), ("4K", "3840x2160")]),
        row("9:16", &[("1K", "864x1536"), ("2K", "1152x2048"), ("4K", "2160x3840")]),
        row("21:9", &[("1K", "1680x720"), ("2K", "2688x1152"), ("4K", "5376x2304")]),
    ]
    .into_iter()
    .collect()
}

fn recommended_xai_size_table() -> BTreeMap<String, BTreeMap<String, String>> {
    [
        row("1:1", &[("1k", "1024x1024"), ("2k", "2048x2048")]),
        row("3:2", &[("1k", "1536x1024"), ("2k", "2304x1536")]),
        row("2:3", &[("1k", "1024x1536"), ("2k", "1536x2304")]),
        row("4:3", &[("1k", "1280x960"), ("2k", "2048x1536")]),
        row("3:4", &[("1k", "960x1280"), ("2k", "1536x2048")]),
        row("16:9", &[("1k", "1536x864"), ("2k", "2048x1152")]),
        row("9:16", &[("1k", "864x1536"), ("2k", "1152x2048")]),
        row("21:9", &[("1k", "1680x720"), ("2k", "2688x1152")]),
    ]
    .into_iter()
    .collect()
}

/// 按 `(Provider, model)` 返回开箱即用且完全通过 `validate_size_tables` 校验的完整推荐能力表。
pub fn recommended_capability(provider: Provider, model: &str) -> ModelCapability {
    match provider {
        Provider::OpenAi | Provider::OpenAiCompat => {
            let legacy = is_legacy_openai_image_model(model);
            let rows = if legacy {
                crate::capability_tables::LEGACY_OPENAI_ROWS
            } else {
                crate::capability_tables::OPENAI_OFFICIAL_ROWS
            };
            let gif_support = !legacy;
            // OpenAiCompat 对已知的 gpt-image-2.5/2.6 sunburst/flare 给出完整官方质量表（含 ultra）；
            // 其余通用第三方中转模型 qualities 留空，避免本地拦截上游支持的任意清晰度/质量档位。
            let qualities = if legacy {
                if provider == Provider::OpenAiCompat {
                    Vec::new()
                } else {
                    vec!["standard".into(), "hd".into(), "auto".into()]
                }
            } else if provider == Provider::OpenAi
                || crate::capability_tables::is_openai_sunburst_or_flare(model)
            {
                crate::capability_tables::official_quality_values(model)
            } else {
                Vec::new()
            };
            ModelCapability {
                sizes: collect_sizes_with_pixels(rows, true),
                size_table: rows_to_size_table(rows),
                supports_custom_size: !legacy,
                qualities,
                output_formats: default_output_formats(gif_support),
                gif_support,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        Provider::Google => {
            let size_table = recommended_google_size_table();
            let sizes = GOOGLE_RATIOS.iter().map(|ratio| (*ratio).to_owned()).collect();
            ModelCapability {
                sizes,
                size_table,
                supports_custom_size: false,
                qualities: vec!["1K".into(), "2K".into(), "4K".into()],
                output_formats: default_output_formats(false),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        Provider::Seedream => {
            let rows = crate::capability_tables::seedream_rows(model);
            let size_table = rows_to_size_table(rows);
            let mut sizes = vec!["auto".to_owned()];
            for (ratio, _) in rows.iter() {
                sizes.push((*ratio).to_owned());
            }
            ModelCapability {
                sizes,
                size_table,
                supports_custom_size: false,
                qualities: crate::capability_tables::quality_values(Provider::Seedream, model),
                output_formats: default_output_formats(false),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        Provider::DashScope => {
            let size_table = builtin_size_table(Provider::DashScope);
            let sizes: Vec<String> = size_table.keys().cloned().collect();
            ModelCapability {
                sizes,
                size_table,
                supports_custom_size: false,
                qualities: vec!["512".into(), "1K".into(), "standard".into(), "2K".into()],
                output_formats: default_output_formats(false),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        Provider::Xai => {
            let size_table = recommended_xai_size_table();
            let sizes = crate::capability_tables::XAI_PICKER_RATIOS
                .iter()
                .map(|ratio| (*ratio).to_owned())
                .collect();
            ModelCapability {
                sizes,
                size_table,
                supports_custom_size: false,
                qualities: vec!["1k".into(), "2k".into()],
                output_formats: default_output_formats(false),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        Provider::Zhipu => {
            let size_table = builtin_size_table(Provider::Zhipu);
            let sizes = collect_sizes_with_pixels(crate::capability_tables::ZHIPU_ROWS, false);
            ModelCapability {
                sizes,
                size_table,
                supports_custom_size: false,
                qualities: vec!["hd".into()],
                output_formats: default_output_formats(false),
                gif_support: false,
                edit_support: false,
                edit_format: None,
                extra_body: None,
            }
        }
    }
}

/// 将空壳或半空壳能力按维度补齐为推荐能力，同时保留用户显式填写的字段：
/// - 9 字段全空壳：整份升级为 `recommended_capability(provider, model)`；
/// - 非全空壳时按维度独立补齐：
///   - `sizes` 与 `size_table` 均为空 → 从推荐表补齐 `sizes`、`size_table` 与 `supports_custom_size`；
///   - `qualities` 为空且推荐表非空 → 从推荐表补齐 `qualities`；
///   - `output_formats` 为空 → 补齐默认输出格式（随 `gif_support` 决定是否包含 `gif`）。
pub fn merge_missing_capability(
    existing: &ModelCapability,
    provider: Provider,
    model: &str,
) -> ModelCapability {
    let recommended = recommended_capability(provider, model);
    if is_empty_capability(existing) {
        return recommended;
    }
    let mut merged = existing.clone();
    if merged.sizes.is_empty() && merged.size_table.is_empty() {
        merged.sizes = recommended.sizes;
        merged.size_table = recommended.size_table;
        merged.supports_custom_size = merged.supports_custom_size || recommended.supports_custom_size;
    }
    if merged.qualities.is_empty() && !recommended.qualities.is_empty() {
        merged.qualities = recommended.qualities;
    }
    if merged.output_formats.is_empty() {
        merged.output_formats = default_output_formats(merged.gif_support);
    }
    merged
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
        // 照 dsh-image-gen 的 capabilities.ts:80-88。
        // ★ 这里原来只有一档 standard：那是历史遗留的「单一中间尺寸」，
        //   而 TS 侧早就改成 512/1K/2K 三档，且默认档是 1K。
        //   结果是用户用默认参数点生成 → 「1:1 比例不支持 1K 清晰度（可用档位：standard）」。
        //   standard 保留为 1K 的别名（TS 侧 dashscopeTier() 就是这么折的）。
        Provider::DashScope => [
            row(
                "1:1",
                &[("512", "512x512"), ("1K", "1024x1024"), ("standard", "1024x1024"), ("2K", "2048x2048")],
            ),
            row(
                "3:2",
                &[("512", "768x512"), ("1K", "1536x1024"), ("standard", "1536x1024"), ("2K", "2046x1364")],
            ),
            row(
                "2:3",
                &[("512", "512x768"), ("1K", "1024x1536"), ("standard", "1024x1536"), ("2K", "1364x2046")],
            ),
            row(
                "4:3",
                &[("512", "640x480"), ("1K", "1152x864"), ("standard", "1152x864"), ("2K", "2048x1536")],
            ),
            row(
                "3:4",
                &[("512", "480x640"), ("1K", "864x1152"), ("standard", "864x1152"), ("2K", "1536x2048")],
            ),
            row(
                "16:9",
                &[("512", "720x405"), ("1K", "1664x928"), ("standard", "1664x928"), ("2K", "2048x1152")],
            ),
            row(
                "9:16",
                &[("512", "405x720"), ("1K", "928x1664"), ("standard", "928x1664"), ("2K", "1152x2048")],
            ),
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
/// 把历史别名折成真实档位。
///
/// `standard` 是 DashScope 早期「单一中间尺寸」的叫法，等价于 1K。
/// 只要表里同时存在 512/1K/2K，它就不再是「唯一档」而是一个排名外的名字 ——
/// 不折掉就会掉进「取最低档」的兜底里，静默降级到 512。
fn normalize_tier_alias(tier: &str) -> &str {
    if tier == "standard" {
        "1K"
    } else {
        tier
    }
}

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
    // 历史别名先折成真实档位再查。不折的话 standard 会落到「取最低档」，
    // 在 512/1K/2K 这种表上就静默变成 512 —— 用户什么都没改，尺寸却腰斩。
    let tier = normalize_tier_alias(tier);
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
    let client = image_http_client(context.timeout_ms)?;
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
    let client = image_http_client(context.timeout_ms)?;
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
                        // ★ 默认档位用 1K，不是 standard。
                //   踩过：DashScope 的档位集合变成 512/1K/standard/2K 之后，
                //   排名集合非空，而 tier_rank("standard") 是 None ——
                //   于是「取不超过请求档的最大档」退化到最低档 0.5（512），
                //   默认参数出图尺寸被腰斩。这里改叫 1K，并在 lookup_size 里归一。
                SizeRequest::Ratio(ratio) => lookup_size(&table, &ratio, tier.unwrap_or("1K"))?,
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
    let client = image_http_client(context.timeout_ms)?;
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

/// 下载公网成品图的超时。
///
/// 比整次请求的超时短：这张图已经生成完了，下载只是取件，
/// 卡住时应当尽快报错，而不是把整个任务的预算耗光。
const MAX_IMAGE_DOWNLOAD_TIMEOUT_MS: u64 = 60_000;

/// 下载上游给回的成品图。
///
/// ★ 这里是 SSRF 的入口：地址由**上游响应**决定，不是用户填的。
///   一条被改过的响应就能让服务端去请求 `http://169.254.169.254/...` 或内网面板，
///   然后把结果当成「图片」带回来。
///
/// 所以分两条路：
/// - **回环**（本机 ComfyUI / 本地中转）：走原来的直连。这条路径是「用户自己配置的本地服务」，
///   拦掉它等于把本地功能全关了 —— ssrf_download 一律拦回环，不能用在这条路上。
/// - **公网**：走 `ssrf_download::download_public_image`，它有地址黑名单 + DNS 钉扎。
async fn download_image(client: &reqwest::Client, location: &str) -> Result<Vec<u8>, ApiError> {
    if location.len() > 2048 {
        return Err(invalid("上游返回的图片地址超过 2048 字符"));
    }
    let url = reqwest::Url::parse(location).map_err(|_| invalid("上游返回的图片地址不合法"))?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(invalid("上游返回的图片地址带有凭据或片段"));
    }
    let is_loopback = url
        .host_str()
        .map(|host| host == "localhost" || host.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false))
        .unwrap_or(false);
    if !is_loopback {
        // 公网：交给带 SSRF 防护的下载器。
        // 它自己会拒绝非 https、非默认端口、私网地址，并且把 DNS 钉在已校验的 IP 上。
        let options = crate::ssrf_download::DownloadOptions {
            max_bytes: MAX_IMAGE_BYTES as usize,
            timeout_ms: MAX_IMAGE_DOWNLOAD_TIMEOUT_MS,
            allow_http: false,
            allow_fake_ip_domain: true,
        };
        let (bytes, _content_type) =
            crate::ssrf_download::download_public_image_with(location, &options)
                .await
                .map_err(|error| ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message: format!("下载上游成品图失败：{error}"),
                    retryable: false,
                })?;
        return Ok(bytes);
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
    let client = image_http_client(context.timeout_ms)?;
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
    let client = image_http_client(context.timeout_ms)?;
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
/// 返回 (body 片段, 实际下发的格式)。第二个值是给响应校验用的：
/// 要了透明背景时我们发的是 png，再拿用户请求的 jpeg 去校验，会把「上游其实没错」判成失败。
fn seedream_output_body(
    extras: &serde_json::Map<String, Value>,
    requested: Option<OutputFormat>,
    allow_background: bool,
) -> Result<(Value, OutputFormat), ApiError> {
    let transparent = extras
        .get("background")
        .and_then(Value::as_str)
        .is_some_and(|value| value.eq_ignore_ascii_case("transparent"));
    let format = if transparent {
        OutputFormat::Png
    } else {
        match requested {
            None => OutputFormat::Jpeg,
            Some(OutputFormat::Png) => OutputFormat::Png,
            Some(OutputFormat::Jpeg) => OutputFormat::Jpeg,
            Some(other) => {
                return Err(unsupported(format!(
                    "Seedream 只支持 png/jpeg 输出，收到 {}",
                    other.as_str()
                )));
            }
        }
    };
    let mut body = json!({ "output_format": format.as_str() });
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
    Ok((body, format))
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
    let (output, format) = seedream_output_body(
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
    // format 只用于挑 wire 上的 output_format，不用于校验返回字节（见 post_seedream）
    let _ = format;
    post_seedream(body, context).await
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
    let (output, format) = seedream_output_body(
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
    // format 只用于挑 wire 上的 output_format，不用于校验返回字节（见 post_seedream）
    let _ = format;
    post_seedream(body, context).await
}

/// 不按 output_format 校验返回字节：Ark 把它当「请求」而不是承诺，
/// 透明背景等场景它会回 png。拿它硬校验会把「上游其实没错」判成失败。
/// 仍然走 validate_provider_image —— 可解码、尺寸合法、不超过 64 MiB。
async fn post_seedream(
    body: Value,
    context: &ImageProviderContext,
) -> Result<GeneratedImage, ApiError> {
    let client = image_http_client(context.timeout_ms)?;
    let response = client
        .post(provider_endpoint(&context.base_url, "generations"))
        .bearer_auth(&context.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| crate::provider_unreachable())?;
    read_provider_image_with(response, &client, &context.base_url, None, None, true).await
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
    let client = image_http_client(context.timeout_ms)?;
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
#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::JoinHandle;

    /// 一个只会按脚本回答的 HTTP 服务：每次 accept 取一条脚本答复。
    /// 用它断言「请求体长什么样」，不去真打 API —— 形状错了才是要防的错。
    fn spawn_mock(replies: Vec<(u16, Vec<u8>)>) -> (String, JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                requests.push(read_request(&mut stream));
                let headers = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(headers.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
            requests
        });
        (format!("http://{address}/v1"), task)
    }

    fn read_request(stream: &mut TcpStream) -> Vec<u8> {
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
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if request.len() >= header_end + length {
                break;
            }
        }
        request
    }

    fn request_line(request: &[u8]) -> String {
        String::from_utf8_lossy(request)
            .lines()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    }

    fn headers_of(request: &[u8]) -> String {
        let text = String::from_utf8_lossy(request);
        match text.find("\r\n\r\n") {
            Some(index) => text[..index].to_ascii_lowercase(),
            None => text.to_ascii_lowercase(),
        }
    }

    fn body_of(request: &[u8]) -> Value {
        let text = String::from_utf8_lossy(request);
        let start = text.find("\r\n\r\n").map(|index| index + 4).unwrap_or(0);
        serde_json::from_str(&text[start..]).unwrap()
    }

    fn png() -> Vec<u8> {
        let image = RgbaImage::from_pixel(2, 2, Rgba([10, 20, 30, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    }

    fn openai_shape_response() -> Vec<u8> {
        json!({"data": [{"b64_json": BASE64.encode(png())}]})
            .to_string()
            .into_bytes()
    }

    fn context(provider: Provider, base_url: String, capability: ModelCapability) -> ImageProviderContext {
        ImageProviderContext {
            provider,
            model: "test-model".into(),
            base_url: reqwest::Url::parse(&base_url).unwrap(),
            capability,
            // 假值带 EXAMPLE 前缀：打包脚本的凭据扫描会拦「像密钥的字符串」，
            // 测试用的占位值没必要长得像真钥匙。
            api_key: "EXAMPLE-test-key".into(),
            // 云端通道的默认档（image_gen_config 的 image_timeout_ms）；
            // 适配器测试不关心超时，但结构体字段必须给值。
            timeout_ms: 150_000,
        }
    }

    fn capability_with(table: &[(&str, &str, &str)]) -> ModelCapability {
        let mut size_table: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (ratio, tier, size) in table {
            size_table
                .entry((*ratio).to_owned())
                .or_default()
                .insert((*tier).to_owned(), (*size).to_owned());
        }
        ModelCapability {
            sizes: Vec::new(),
            size_table,
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: true,
            edit_format: None,
            extra_body: None,
        }
    }

    fn generate_request(size: &str, quality: Option<&str>) -> ImageGenerateRequest {
        ImageGenerateRequest {
            profile_id: "p".into(),
            model: Some("test-model".into()),
            prompt: "画一只猫".into(),
            size: size.into(),
            quality: quality.map(str::to_owned),
            output_format: None,
            frame_count: None,
            frame_duration_ms: None,
            extra_body: None,
            request_id: None,
            count: None,
        }
    }

    fn edit_request(size: Option<&str>, quality: Option<&str>, images: usize) -> ImageEditRequest {
        ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "p".into(),
                model: Some("test-model".into()),
                prompt: "把背景换成海边".into(),
                size: size.map(str::to_owned),
                quality: quality.map(str::to_owned),
                output_format: None,
                extra_body: None,
                request_id: None,
            },
            images: (0..images)
                .map(|_| ImageInput {
                    filename: "ref.png".into(),
                    media_type: "image/png".into(),
                    bytes: png(),
                })
                .collect(),
        }
    }

    #[tokio::test]
    async fn google_generation_posts_interactions_with_api_key_header_and_ratio() {
        let (base_url, server) = spawn_mock(vec![(
            200,
            json!({"output_image": {"data": BASE64.encode(png()), "mime_type": "image/png"}})
                .to_string()
                .into_bytes(),
        )]);
        let context = context(
            Provider::Google,
            base_url,
            capability_with(&[("3:2", "2K", "2496x1664")]),
        );
        let image = generate(
            Provider::Google,
            &generate_request("3:2", Some("2K")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        // 端点、鉴权头：这两条错了要么 404、要么 401
        assert!(request_line(&request).contains("post /v1/interactions "));
        // headers_of 会把整段 header 转小写，断言必须跟着小写。
        assert!(headers_of(&request).contains("x-goog-api-key: example-test-key"));
        assert!(!headers_of(&request).contains("authorization:"));
        // body 的三个关键字段
        let body = body_of(&request);
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["input"], "画一只猫");
        assert_eq!(body["response_format"]["type"], "image");
        assert_eq!(body["response_format"]["aspect_ratio"], "3:2");
        assert_eq!(body["response_format"]["image_size"], "2K");
        assert_eq!(image.1, "image/png");
    }

    #[tokio::test]
    async fn google_edit_labels_multi_reference_images() {
        let (base_url, server) = spawn_mock(vec![(
            200,
            json!({"steps": [{"type": "model_output", "content": [
                {"type": "text", "text": "ok"},
                {"type": "image", "data": BASE64.encode(png()), "mime_type": "image/png"}
            ]}]})
            .to_string()
            .into_bytes(),
        )]);
        let context = context(Provider::Google, base_url, capability_with(&[]));
        edit(Provider::Google, &edit_request(Some("1:1"), None, 2), &context)
            .await
            .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        let body = body_of(&request);
        let blocks = body["input"].as_array().unwrap();
        // 多图时必须带「图 N (Image N):」前缀，模型才知道「第二张」指谁
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "图 1 (Image 1):");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[2]["text"], "图 2 (Image 2):");
        assert_eq!(blocks[4]["type"], "text");
        assert_eq!(body["response_format"]["aspect_ratio"], "1:1");
    }

    #[tokio::test]
    async fn dashscope_generation_uses_star_size_and_messages() {
        let (base_url, server) = spawn_mock(vec![(
            500,
            b"{}".to_vec(),
        )]);
        let context = context(
            Provider::DashScope,
            base_url,
            capability_with(&[("3:2", "standard", "1536x1024")]),
        );
        let error = generate(
            Provider::DashScope,
            &generate_request("3:2", None),
            &context,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UpstreamError);
        let request = server.join().unwrap().pop().unwrap();
        assert!(request_line(&request)
            .contains("post /v1/services/aigc/multimodal-generation/generation "));
        assert!(headers_of(&request).contains("authorization: bearer example-test-key"));
        let body = body_of(&request);
        assert_eq!(body["input"]["messages"][0]["role"], "user");
        assert_eq!(body["input"]["messages"][0]["content"][0]["text"], "画一只猫");
        // 星号，不是 x —— 写 x 上游会当成无法解析的尺寸
        assert_eq!(body["parameters"]["size"], "1536*1024");
        assert!(body["parameters"].get("prompt_extend").is_none());
    }

    #[tokio::test]
    async fn dashscope_edit_sets_prompt_extend_and_rejects_a_fourth_image() {
        let (base_url, server) = spawn_mock(vec![(500, b"{}".to_vec())]);
        let context = context(
            Provider::DashScope,
            base_url.clone(),
            capability_with(&[("1:1", "standard", "1024x1024")]),
        );
        let _ = edit(
            Provider::DashScope,
            &edit_request(None, None, 2),
            &context,
        )
        .await;
        let request = server.join().unwrap().pop().unwrap();
        let body = body_of(&request);
        // 编辑必须开 prompt_extend，否则「换背景」这类指令会几乎不生效
        assert_eq!(body["parameters"]["prompt_extend"], true);
        // 参考图块就是 {image: data-url}，没有 type 字段（lib/index.js:7284）
        assert!(body["input"]["messages"][0]["content"][0]["image"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert_eq!(
            body["input"]["messages"][0]["content"][2]["text"],
            "把背景换成海边"
        );

        let too_many = edit(
            Provider::DashScope,
            &edit_request(None, None, 4),
            &context,
        )
        .await
        .unwrap_err();
        assert_eq!(too_many.code, ApiErrorCode::UnsupportedCapability);
        assert!(too_many.message.contains("最多 3 张"));
    }

    #[tokio::test]
    async fn xai_generation_omits_size_and_sends_lowercase_resolution() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(Provider::Xai, base_url, capability_with(&[]));
        generate(
            Provider::Xai,
            &generate_request("16:9", Some("2K")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        assert!(request_line(&request).contains("post /v1/images/generations "));
        let body = body_of(&request);
        // xAI 没有 size：带上它上游直接拒
        assert!(body.get("size").is_none());
        assert_eq!(body["aspect_ratio"], "16:9");
        assert_eq!(body["resolution"], "2k");
    }

    #[tokio::test]
    async fn xai_pixel_size_is_reduced_by_gcd_and_foreign_ratios_are_rejected() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(Provider::Xai, base_url, capability_with(&[]));
        generate(
            Provider::Xai,
            &generate_request("1536x1024", Some("1k")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        assert_eq!(body_of(&request)["aspect_ratio"], "3:2");

        // 1000x999 还原成 1000:999，不是 xAI 支持的比例 —— 不能四舍五入成 1:1
        let error = generate(
            Provider::Xai,
            &generate_request("1000x999", None),
            &context,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("1000:999"));
    }

    #[tokio::test]
    async fn seedream_generation_never_sends_background_and_posts_to_generations() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let mut capability = capability_with(&[("1:1", "2K", "2048x2048")]);
        capability.extra_body = Some(json!({"background": "transparent", "watermark": false}));
        let context = context(Provider::Seedream, base_url, capability);
        generate(
            Provider::Seedream,
            &generate_request("1:1", Some("2K")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        let body = body_of(&request);
        assert_eq!(body["size"], "2048x2048");
        // 生成端带 background 上游必 400 —— 这条是硬约束
        assert!(body.get("background").is_none());
        // 配置了 transparent 就必须改 png：jpeg 会丢掉 alpha
        assert_eq!(body["output_format"], "png");
        assert_eq!(body["watermark"], false);
        assert_eq!(body["response_format"], "b64_json");
        assert!(request_line(&request).contains("post /v1/images/generations "));
    }

    #[tokio::test]
    async fn seedream_edit_posts_to_generations_and_only_single_image_keeps_background() {
        let (base_url, server) = spawn_mock(vec![
            (200, openai_shape_response()),
            (200, openai_shape_response()),
        ]);
        let mut capability = capability_with(&[("1:1", "2K", "2048x2048")]);
        capability.extra_body = Some(json!({"background": "transparent"}));
        let context = context(Provider::Seedream, base_url, capability);

        edit(
            Provider::Seedream,
            &edit_request(None, None, 1),
            &context,
        )
        .await
        .unwrap();
        edit(
            Provider::Seedream,
            &edit_request(None, None, 2),
            &context,
        )
        .await
        .unwrap();
        let requests = server.join().unwrap();
        let single = body_of(&requests[0]);
        let multi = body_of(&requests[1]);
        // 没有 edits 端点：编辑也打 generations
        assert!(request_line(&requests[0]).contains("post /v1/images/generations "));
        assert!(single["image"].is_array());
        assert_eq!(single["background"], "transparent");
        assert_eq!(single["output_format"], "png");
        // 多图时 background 必须去掉，否则整条请求被拒
        assert!(multi.get("background").is_none());
        assert_eq!(multi["image"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn seedream_auto_size_sends_the_tier_label_instead_of_guessing_pixels() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(
            Provider::Seedream,
            base_url,
            capability_with(&[("1:1", "2K", "2048x2048")]),
        );
        generate(
            Provider::Seedream,
            &generate_request("auto", Some("4K")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        // auto 时发档位标签本身；替用户挑一个像素等于改了他的尺寸
        assert_eq!(body_of(&request)["size"], "4K");
    }

    #[tokio::test]
    async fn zhipu_generation_sends_hd_quality_and_pixel_size() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(
            Provider::Zhipu,
            base_url,
            capability_with(&[("16:9", "hd", "1728x960")]),
        );
        generate(
            Provider::Zhipu,
            &generate_request("16:9", Some("hd")),
            &context,
        )
        .await
        .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        let body = body_of(&request);
        assert!(request_line(&request).contains("post /v1/images/generations "));
        assert_eq!(body["size"], "1728x960");
        assert_eq!(body["quality"], "hd");
    }

    #[test]
    fn builtin_tables_cover_every_advertised_ratio_and_never_round_up() {
        let seedream = builtin_size_table(Provider::Seedream);
        assert_eq!(seedream["1:1"]["2K"], "2048x2048");
        // 1K 已被官方移除：请求 1K 必须求不出值（求出来就是往上取，等于多花钱）
        assert_eq!(size_for_in(&seedream, "1:1", "1K"), None);
        let dashscope = builtin_size_table(Provider::DashScope);
        assert_eq!(dashscope["16:9"]["standard"], "1664x928");
        let zhipu = builtin_size_table(Provider::Zhipu);
        assert_eq!(zhipu["9:16"]["hd"], "960x1728");
    }

    #[test]
    fn profile_size_table_overrides_the_builtin_one() {
        let capability = capability_with(&[("1:1", "2K", "1024x1024")]);
        let table = effective_table(&capability, Provider::Seedream);
        assert_eq!(table["1:1"]["2K"], "1024x1024");
        assert_eq!(table.len(), 1);
        // 没配表时退回内置官方表，而不是报「没有尺寸」
        let empty = capability_with(&[]);
        assert!(effective_table(&empty, Provider::Seedream).contains_key("21:9"));
    }

    // ───────── 以下为补测：五家请求体形状 + 尺寸解析语义 ─────────

    fn google_reply() -> Vec<u8> {
        json!({"output_image": {"data": BASE64.encode(png()), "mime_type": "image/png"}})
            .to_string()
            .into_bytes()
    }

    #[tokio::test]
    async fn google_endpoint_keeps_the_api_version_and_never_targets_an_images_path() {
        let (base_url, server) = spawn_mock(vec![(200, google_reply()), (200, google_reply())]);
        // 第一种：用户只填到 .../v1beta；第二种：用户把整条 .../v1beta/interactions 都填了
        let short = context(
            Provider::Google,
            base_url.replacen("/v1", "/v1beta", 1),
            capability_with(&[]),
        );
        generate(Provider::Google, &generate_request("1:1", None), &short)
            .await
            .unwrap();
        let full = context(
            Provider::Google,
            base_url.replacen("/v1", "/v1beta/interactions", 1),
            capability_with(&[]),
        );
        generate(Provider::Google, &generate_request("1:1", None), &full)
            .await
            .unwrap();
        let requests = server.join().unwrap();
        let short_line = request_line(&requests[0]);
        let full_line = request_line(&requests[1]);
        assert!(
            short_line.contains("post /v1beta/interactions "),
            "Google 端点应是 .../v1beta/interactions，实际请求行 = {short_line}"
        );
        assert!(
            !short_line.contains("/images/"),
            "Google 不走 images/* 端点，实际请求行 = {short_line}"
        );
        assert!(
            full_line.contains("post /v1beta/interactions "),
            "已经带 /interactions 的 base 不该再被拼接一次，实际请求行 = {full_line}"
        );
        assert!(
            !full_line.contains("/interactions/interactions"),
            "重复拼接 /interactions 会让上游 404，实际请求行 = {full_line}"
        );
    }

    #[tokio::test]
    async fn google_response_format_carries_ratio_and_image_size_but_no_size_field() {
        let (base_url, server) = spawn_mock(vec![(200, google_reply())]);
        let context = context(Provider::Google, base_url, capability_with(&[]));
        generate(
            Provider::Google,
            &generate_request("16:9", Some("1k")),
            &context,
        )
        .await
        .unwrap();
        let body = body_of(&server.join().unwrap().pop().unwrap());
        assert!(
            body.get("size").is_none(),
            "Google 只认 response_format.image_size，body 顶层不该出现 size，实际 body = {body}"
        );
        assert_eq!(
            body["response_format"]["aspect_ratio"], "16:9",
            "aspect_ratio 应原样下发 16:9，实际 = {}",
            body["response_format"]["aspect_ratio"]
        );
        assert_eq!(
            body["response_format"]["image_size"], "1K",
            "image_size 应被规整成大写 1K（小写 k 上游不认），实际 = {}",
            body["response_format"]["image_size"]
        );
        assert_eq!(
            body["response_format"]["mime_type"], "image/jpeg",
            "没指定输出格式时应按上游默认 jpeg 要，实际 = {}",
            body["response_format"]["mime_type"]
        );
    }

    #[tokio::test]
    async fn google_pixel_size_is_converted_into_an_aspect_ratio() {
        let (base_url, server) = spawn_mock(vec![(200, google_reply()), (200, google_reply())]);
        let context = context(Provider::Google, base_url, capability_with(&[]));
        for size in ["1024x1024", "1920x1080"] {
            generate(Provider::Google, &generate_request(size, None), &context)
                .await
                .unwrap();
        }
        let requests = server.join().unwrap();
        let square = body_of(&requests[0])["response_format"]["aspect_ratio"].clone();
        let wide = body_of(&requests[1])["response_format"]["aspect_ratio"].clone();
        assert_eq!(
            square, "1:1",
            "1024x1024 应约成 1:1，实际 = {square}"
        );
        assert_eq!(
            wide, "16:9",
            "1920x1080 应约成 16:9（gcd 相除，不四舍五入），实际 = {wide}"
        );
    }

    #[tokio::test]
    async fn google_refuses_ratios_outside_its_ten_step_whitelist() {
        let (base_url, server) = spawn_mock(vec![]);
        let context = context(Provider::Google, base_url, capability_with(&[]));
        let error = generate(Provider::Google, &generate_request("7:3", None), &context)
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            ApiErrorCode::UnsupportedCapability,
            "7:3 不在 Google 的 10 档比例里，应报 UnsupportedCapability，实际消息 = {}",
            error.message
        );
        assert!(
            error.message.contains("7:3"),
            "错误里要点名被拒的比例，实际 = {}",
            error.message
        );
        assert!(
            error.message.contains("21:9"),
            "错误里要列出可选比例，实际 = {}",
            error.message
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn dashscope_pixel_size_is_sent_with_a_star_separator() {
        let (base_url, server) = spawn_mock(vec![(500, b"{}".to_vec())]);
        let context = context(Provider::DashScope, base_url, capability_with(&[]));
        let _ = generate(
            Provider::DashScope,
            &generate_request("1024x1024", None),
            &context,
        )
        .await;
        let body = body_of(&server.join().unwrap().pop().unwrap());
        let size = body["parameters"]["size"].as_str().unwrap_or_default().to_owned();
        assert_eq!(
            size, "1024*1024",
            "DashScope 尺寸形态是 WIDTH*HEIGHT（星号），写成 x 上游当成无法解析，实际 = {size}"
        );
        assert!(
            !size.contains('x'),
            "尺寸里不该出现 x 分隔符，实际 = {size}"
        );
    }

    #[tokio::test]
    async fn dashscope_edit_pairs_every_reference_image_with_the_prompt() {
        let (base_url, server) = spawn_mock(vec![(500, b"{}".to_vec())]);
        let context = context(
            Provider::DashScope,
            base_url,
            capability_with(&[("1:1", "standard", "1024x1024")]),
        );
        let _ = edit(Provider::DashScope, &edit_request(None, None, 3), &context).await;
        let body = body_of(&server.join().unwrap().pop().unwrap());
        let content = body["input"]["messages"][0]["content"]
            .as_array()
            .expect("DashScope messages[0].content 必须是数组");
        assert_eq!(
            content.len(),
            4,
            "3 张参考图 + 1 句提示词应得到 4 个 content 块，实际 {} 个",
            content.len()
        );
        for (index, block) in content.iter().take(3).enumerate() {
            let image = block.get("image").and_then(Value::as_str).unwrap_or_default();
            assert!(
                image.starts_with("data:image/png;base64,"),
                "第 {} 个块应是参考图的 data-url，实际 = {block}",
                index + 1
            );
            assert_eq!(
                block.as_object().map(|object| object.len()),
                Some(1),
                "参考图块只该有 image 一个键，实际 = {block}"
            );
        }
        assert_eq!(
            content[3]["text"], "把背景换成海边",
            "最后一块必须是提示词文本，实际 = {}",
            content[3]["text"]
        );
        assert_eq!(
            body["parameters"]["prompt_extend"], true,
            "编辑必须开 prompt_extend，实际 = {}",
            body["parameters"]["prompt_extend"]
        );
        assert_eq!(
            body["parameters"]["size"], "1024*1024",
            "编辑同样要带尺寸，实际 = {}",
            body["parameters"]["size"]
        );
    }

    #[tokio::test]
    async fn xai_edit_posts_json_references_instead_of_multipart() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(Provider::Xai, base_url, capability_with(&[]));
        edit(Provider::Xai, &edit_request(Some("1:1"), Some("1K"), 1), &context)
            .await
            .unwrap();
        let request = server.join().unwrap().pop().unwrap();
        let line = request_line(&request);
        let headers = headers_of(&request);
        assert!(
            line.contains("post /v1/images/edits "),
            "xAI 编辑打 /images/edits，实际请求行 = {line}"
        );
        assert!(
            headers.contains("content-type: application/json"),
            "xAI 编辑走 JSON，content-type 应是 application/json，实际请求头 = {headers}"
        );
        assert!(
            !headers.contains("multipart/form-data"),
            "xAI 编辑不该发 multipart，实际请求头 = {headers}"
        );
        let body = body_of(&request);
        assert!(
            body.get("size").is_none(),
            "xAI 没有 size 字段，带上它上游直接拒，实际 body = {body}"
        );
        assert_eq!(
            body["aspect_ratio"], "1:1",
            "显式档位要下发 aspect_ratio，实际 = {}",
            body["aspect_ratio"]
        );
        assert_eq!(
            body["resolution"], "1k",
            "resolution 必须是小写 1k，大写上游不认，实际 = {}",
            body["resolution"]
        );
        assert_eq!(
            body["image"]["type"], "image_url",
            "单图参考应放在 image 里且 type 为 image_url，实际 = {}",
            body["image"]
        );
        let url = body["image"]["url"].as_str().unwrap_or_default();
        assert!(
            url.starts_with("data:image/png;base64,"),
            "参考图应内联成 data-url，实际 = {url}"
        );
        assert!(
            body.get("images").is_none(),
            "单图时不该出现复数 images，实际 body = {body}"
        );
    }

    #[tokio::test]
    async fn xai_edit_switches_to_an_images_array_when_several_references_are_given() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(Provider::Xai, base_url, capability_with(&[]));
        edit(Provider::Xai, &edit_request(Some("1:1"), None, 3), &context)
            .await
            .unwrap();
        let body = body_of(&server.join().unwrap().pop().unwrap());
        let images = body["images"]
            .as_array()
            .expect("多图时 xAI 应发 images 数组");
        assert_eq!(
            images.len(),
            3,
            "3 张参考图应得到 3 个 images 元素，实际 {} 个",
            images.len()
        );
        assert!(
            body.get("image").is_none(),
            "多图时不该再带单数 image，实际 body = {body}"
        );
        assert!(
            body.get("resolution").is_none(),
            "没填清晰度时不该发 resolution（省略=上游默认），实际 body = {body}"
        );
    }

    #[tokio::test]
    async fn seedream_output_format_defaults_to_jpeg_when_nothing_is_configured() {
        let (base_url, server) = spawn_mock(vec![(200, openai_shape_response())]);
        let context = context(
            Provider::Seedream,
            base_url,
            capability_with(&[("1:1", "2K", "2048x2048")]),
        );
        generate(
            Provider::Seedream,
            &generate_request("1:1", Some("2K")),
            &context,
        )
        .await
        .unwrap();
        let body = body_of(&server.join().unwrap().pop().unwrap());
        assert_eq!(
            body["output_format"], "jpeg",
            "没配 transparent、也没指定格式时，output_format 默认 jpeg（上游默认），实际 = {}",
            body["output_format"]
        );
        assert!(
            body.get("background").is_none(),
            "生成端永远不带 background，实际 body = {body}"
        );
    }

    #[tokio::test]
    async fn seedream_transparent_background_overrides_an_explicit_jpeg_request() {
        let (base_url, server) = spawn_mock(vec![
            (200, openai_shape_response()),
            (200, openai_shape_response()),
        ]);
        let mut capability = capability_with(&[("1:1", "2K", "2048x2048")]);
        capability.extra_body = Some(json!({"background": "transparent"}));
        let context = context(Provider::Seedream, base_url, capability);

        let mut generate_call = generate_request("1:1", Some("2K"));
        generate_call.output_format = Some(OutputFormat::Jpeg);
        generate(Provider::Seedream, &generate_call, &context).await.unwrap();

        let mut edit_call = edit_request(None, None, 1);
        edit_call.metadata.output_format = Some(OutputFormat::Jpeg);
        edit(Provider::Seedream, &edit_call, &context).await.unwrap();

        let requests = server.join().unwrap();
        let generated = body_of(&requests[0]);
        let edited = body_of(&requests[1]);
        assert_eq!(
            generated["output_format"], "png",
            "要透明背景时即使请求 jpeg 也必须改 png，否则 alpha 被丢掉、拿到透明黑影，实际 = {}",
            generated["output_format"]
        );
        assert!(
            generated.get("background").is_none(),
            "生成端带 background 上游必 400，实际 body = {generated}"
        );
        assert_eq!(
            edited["output_format"], "png",
            "编辑端同样要跟着 transparent 改成 png，实际 = {}",
            edited["output_format"]
        );
        assert_eq!(
            edited["background"], "transparent",
            "编辑且恰好一张参考图时才带 background，实际 = {}",
            edited["background"]
        );
    }

    #[tokio::test]
    async fn zhipu_always_sends_hd_quality_whatever_tier_was_asked_for() {
        let (base_url, server) = spawn_mock(vec![
            (200, openai_shape_response()),
            (200, openai_shape_response()),
        ]);
        let context = context(
            Provider::Zhipu,
            base_url,
            capability_with(&[("16:9", "hd", "1728x960")]),
        );
        generate(
            Provider::Zhipu,
            &generate_request("16:9", Some("standard")),
            &context,
        )
        .await
        .unwrap();
        generate(Provider::Zhipu, &generate_request("16:9", None), &context)
            .await
            .unwrap();
        let requests = server.join().unwrap();
        for index in 0..2 {
            let body = body_of(&requests[index]);
            assert_eq!(
                body["quality"], "hd",
                "智谱只有 hd 一档，第 {} 次请求实际 quality = {}",
                index + 1,
                body["quality"]
            );
            let size = body["size"].as_str().unwrap_or_default();
            assert_eq!(
                size.split('x').count(),
                2,
                "智谱尺寸必须是 WIDTHxHEIGHT，实际 = {size}"
            );
        }
        assert_eq!(
            body_of(&requests[0])["size"], "1728x960",
            "16:9 + hd 应求到表里的 1728x960，实际 = {}",
            body_of(&requests[0])["size"]
        );
    }

    #[tokio::test]
    async fn zhipu_edit_is_refused_before_any_request_is_sent() {
        let (base_url, server) = spawn_mock(vec![]);
        let context = context(Provider::Zhipu, base_url, capability_with(&[]));
        let error = edit(Provider::Zhipu, &edit_request(None, None, 1), &context)
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            ApiErrorCode::UnsupportedCapability,
            "智谱没有编辑端点，应报 UnsupportedCapability，实际消息 = {}",
            error.message
        );
        assert!(
            error.message.contains("没有图像编辑能力"),
            "错误要说清是「没有这个能力」而不是别的，实际 = {}",
            error.message
        );
        // 没有脚本答复：真发了请求这条 join 会一直等在 accept 上
        server.join().unwrap();
    }

    #[test]
    fn parse_size_request_tells_auto_ratio_and_pixels_apart() {
        assert!(
            matches!(parse_size_request("").unwrap(), SizeRequest::Auto),
            "空串应视为 auto"
        );
        assert!(
            matches!(parse_size_request("auto").unwrap(), SizeRequest::Auto),
            "auto 字面量应视为 auto"
        );
        assert!(
            matches!(parse_size_request("AUTO").unwrap(), SizeRequest::Auto),
            "auto 不分大小写"
        );
        assert!(
            matches!(parse_size_request("   ").unwrap(), SizeRequest::Auto),
            "纯空白应视为 auto"
        );
        match parse_size_request(" 16:9 ").unwrap() {
            SizeRequest::Ratio(ratio) => {
                assert_eq!(ratio, "16:9", "比例应去掉首尾空格再下发，实际 = {ratio}")
            }
            _ => panic!("16:9 应解析成比例"),
        }
        match parse_size_request("1024x1024").unwrap() {
            SizeRequest::Pixels(width, height) => assert_eq!(
                (width, height),
                (1024, 1024),
                "像素尺寸应解析成 (1024, 1024)，实际 = ({width}, {height})"
            ),
            _ => panic!("1024x1024 应解析成像素尺寸"),
        }
        // 星号是 DashScope 的下发形态，不是用户输入形态 —— 输入直接报错，不要猜
        let starred = match parse_size_request("1024*1024") {
            Ok(_) => panic!("1024*1024 不是合法尺寸，应报错而不是当成像素尺寸"),
            Err(error) => error,
        };
        assert_eq!(
            starred.code,
            ApiErrorCode::InvalidRequest,
            "1024*1024 不是合法输入，应报 InvalidRequest，实际消息 = {}",
            starred.message
        );
        let zero = match parse_size_request("0x100") {
            Ok(_) => panic!("0x100 含 0 边，应报错"),
            Err(error) => error,
        };
        assert_eq!(
            zero.code,
            ApiErrorCode::InvalidRequest,
            "0 宽不是合法尺寸，应报 InvalidRequest，实际消息 = {}",
            zero.message
        );
    }

    #[test]
    fn lookup_size_never_rounds_up_to_a_higher_tier() {
        // 任务点名的例子：表里只有 1K 与 4K，请求 2K
        let sparse = capability_with(&[
            ("1:1", "1K", "1024x1024"),
            ("1:1", "4K", "4096x4096"),
        ])
        .size_table;
        assert_eq!(
            lookup_size(&sparse, "1:1", "2K").unwrap(),
            "1024x1024",
            "请求 2K 而表里只有 1K/4K 时必须降到 1K，绝不能升到 4K（猜高一档 = 悄悄多花钱）"
        );

        let dense = capability_with(&[
            ("1:1", "2K", "2048x2048"),
            ("1:1", "4K", "4096x4096"),
        ])
        .size_table;
        assert_eq!(
            lookup_size(&dense, "1:1", "3K").unwrap(),
            "2048x2048",
            "表里没有 3K 时应取不超过 3K 的最大档 2K，实际不是 2K"
        );
        assert_eq!(
            lookup_size(&dense, "1:1", "4K").unwrap(),
            "4096x4096",
            "恰好请求 4K 时应命中 4K，实际不是 4K"
        );
        assert_eq!(
            lookup_size(&dense, "1:1", "2K").unwrap(),
            "2048x2048",
            "恰好请求 2K 时应命中 2K，实际不是 2K"
        );

        // 所有档位都高于请求档位 → 报错，绝不静默抬高
        let too_high = lookup_size(&dense, "1:1", "1K").unwrap_err();
        assert_eq!(
            too_high.code,
            ApiErrorCode::UnsupportedCapability,
            "1K 低于表里所有档位时应报 UnsupportedCapability，实际消息 = {}",
            too_high.message
        );
        assert!(
            too_high.message.contains("1K")
                && too_high.message.contains("2K")
                && too_high.message.contains("4K"),
            "错误要同时点出请求档位与可用档位，实际 = {}",
            too_high.message
        );

        // 比例本身不存在 → 报错，并列出可选比例
        let missing = lookup_size(&dense, "16:9", "2K").unwrap_err();
        assert_eq!(
            missing.code,
            ApiErrorCode::UnsupportedCapability,
            "表里没有 16:9 时应报 UnsupportedCapability，实际消息 = {}",
            missing.message
        );
        assert!(
            missing.message.contains("16:9") && missing.message.contains("1:1"),
            "错误要同时点出被拒比例与可选比例，实际 = {}",
            missing.message
        );
    }

    /// standard 是 1K 的历史别名，查询前必须折掉。
    ///
    /// 踩过：DashScope 的档位集合变成 512/1K/standard/2K 之后，
    /// 「取不超过请求档的最大档」对 tier_rank("standard")=None 会退化到最低档 512，
    /// 于是用户什么都没改、默认参数出图尺寸被腰斩。
    #[test]
    fn standard_is_folded_to_1k_before_lookup() {
        let table = capability_with(&[
            ("1:1", "512", "512x512"),
            ("1:1", "1K", "1024x1024"),
            ("1:1", "2K", "2048x2048"),
        ])
        .size_table;
        assert_eq!(
            lookup_size(&table, "1:1", "standard").unwrap(),
            "1024x1024",
            "standard 应当等于 1K，不能掉到最低档 512"
        );
        // 显式请求 1K 也要走到同一格
        assert_eq!(lookup_size(&table, "1:1", "1K").unwrap(), "1024x1024");
    }

    #[test]
    fn lookup_size_falls_back_to_the_lowest_tier_for_unparseable_tier_names() {
        // 档位只到 2K/4K，而请求 1K：没有更低的档可降。
        // 「只降不升」说的是不许悄悄升档多花钱，所以这里该报错，不是抬到 2K。
        let numeric = capability_with(&[
            ("1:1", "2K", "2048x2048"),
            ("1:1", "4K", "4096x4096"),
        ])
        .size_table;
        let rejected = lookup_size(&numeric, "1:1", "1K").unwrap_err();
        assert!(
            rejected.message.contains("2K") && rejected.message.contains("4K"),
            "报错要列出可用档位，实际 = {}",
            rejected.message
        );

        // 平表（每个比例只有一个尺寸）：按字面命中，否则取该比例唯一那档
        let flat = capability_with(&[("1:1", "standard", "1024x1024")]).size_table;
        assert_eq!(
            lookup_size(&flat, "1:1", "standard").unwrap(),
            "1024x1024",
            "平表里按字面命中，实际不是 1024x1024"
        );
        assert_eq!(
            lookup_size(&flat, "1:1", "hd").unwrap(),
            "1024x1024",
            "平表里没有该档位时应取该比例唯一那档，而不是报「清晰度不支持」"
        );
    }

    #[test]
    fn only_the_pixel_table_providers_have_builtin_size_tables() {
        // Google / xAI 只发比例（+清晰度），根本没有像素表 —— 有表反而说明有人误加了一份
        assert!(
            builtin_size_table(Provider::Google).is_empty(),
            "Google 只用 response_format.aspect_ratio + image_size，不该有内置像素表"
        );
        assert!(
            builtin_size_table(Provider::Xai).is_empty(),
            "xAI 只用 aspect_ratio + resolution，不该有内置像素表"
        );

        let seedream = builtin_size_table(Provider::Seedream);
        assert_eq!(
            seedream.len(),
            8,
            "Seedream 内置表应有 8 个比例，实际 = {:?}",
            seedream.keys().collect::<Vec<_>>()
        );
        for (ratio, tiers) in &seedream {
            assert_eq!(
                tiers.len(),
                3,
                "Seedream {ratio} 应有 2K/3K/4K 三档，实际 = {:?}",
                tiers.keys().collect::<Vec<_>>()
            );
            assert!(
                !tiers.contains_key("1K"),
                "Seedream {ratio} 的 1K 档已被官方移除，表里不该有它（有它就会往上取）"
            );
        }

        let dashscope = builtin_size_table(Provider::DashScope);
        assert_eq!(
            dashscope.len(),
            7,
            "DashScope 内置表应有 7 个比例，实际 = {:?}",
            dashscope.keys().collect::<Vec<_>>()
        );
        // ★ 这里原来断言「只有 standard 一档」—— 那是旧表的事实，也是
        //   「默认参数点生成就报错」的根源：TS 侧早已是 512/1K/2K 且默认 1K，
        //   我们停在单一中间尺寸上，于是 1K 请求必然查不到档位。
        for (ratio, tiers) in &dashscope {
            for tier in ["512", "1K", "2K"] {
                assert!(
                    tiers.contains_key(tier),
                    "DashScope {ratio} 缺 {tier} 档，实际 = {:?}",
                    tiers.keys().collect::<Vec<_>>()
                );
            }
            // standard 是 1K 的历史别名，两者必须指向同一个像素值，
            // 否则用老配置发出来的请求会拿到一个和界面显示不一样的尺寸。
            assert_eq!(
                tiers.get("standard"),
                tiers.get("1K"),
                "DashScope {ratio} 的 standard 应等价于 1K"
            );
        }

        let zhipu = builtin_size_table(Provider::Zhipu);
        assert_eq!(
            zhipu.len(),
            7,
            "智谱内置表应有 7 个比例，实际 = {:?}",
            zhipu.keys().collect::<Vec<_>>()
        );
        for (ratio, tiers) in &zhipu {
            assert_eq!(
                tiers.len(),
                1,
                "智谱 {ratio} 只有 hd 一档，实际 = {:?}",
                tiers.keys().collect::<Vec<_>>()
            );
        }
    }

    fn empty_shell_capability() -> ModelCapability {
        ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::new(),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        }
    }

    #[test]
    fn is_empty_capability_distinguishes_blank_shells_from_configured_entries() {
        let blank = empty_shell_capability();
        assert!(is_empty_capability(&blank));

        let mut with_edit = blank.clone();
        with_edit.edit_support = true;
        assert!(!is_empty_capability(&with_edit));

        let mut with_size = blank.clone();
        with_size.sizes.push("1024x1024".into());
        assert!(!is_empty_capability(&with_size));

        let mut with_extra = blank;
        with_extra.extra_body = Some(json!({"watermark": false}));
        assert!(!is_empty_capability(&with_extra));
    }

    #[test]
    fn recommended_and_merged_capabilities_cover_all_seven_providers() {
        let cases = [
            (Provider::OpenAi, "gpt-image-2", true, true, true),
            (Provider::OpenAi, "gpt-image-2.5-sunburst", true, true, true),
            (Provider::OpenAi, "dall-e-3", true, false, false),
            (Provider::OpenAiCompat, "gpt-image-2.6-sunburst", true, true, true),
            (Provider::OpenAiCompat, "dall-e-2", true, false, false),
            (Provider::Google, "gemini-3.1-flash-image", true, false, false),
            (Provider::Seedream, "doubao-seedream-5-0-260128", true, false, false),
            (Provider::Seedream, "doubao-seedream-5-0-pro-260128", true, false, false),
            (Provider::DashScope, "qwen-image-3.0", true, false, false),
            (Provider::Xai, "grok-imagine-image", true, false, false),
            (Provider::Zhipu, "glm-image", false, false, false),
        ];
        for (provider, model, expect_edit, expect_gif, expect_custom) in cases {
            let cap = recommended_capability(provider, model);
            assert!(!is_empty_capability(&cap), "{provider:?}/{model} 不应为空壳");
            assert_eq!(cap.edit_support, expect_edit, "{provider:?}/{model} edit_support 不符");
            assert_eq!(cap.gif_support, expect_gif, "{provider:?}/{model} gif_support 不符");
            assert_eq!(
                cap.supports_custom_size, expect_custom,
                "{provider:?}/{model} supports_custom_size 不符"
            );
            assert!(!cap.size_table.is_empty(), "{provider:?}/{model} 缺少 size_table");
            assert!(
                cap.output_formats.iter().any(|f| f == "png")
                    && cap.output_formats.iter().any(|f| f == "jpeg")
                    && cap.output_formats.iter().any(|f| f == "webp"),
                "{provider:?}/{model} 缺少基础输出格式：{:?}",
                cap.output_formats
            );
            if expect_gif {
                assert!(
                    cap.output_formats.iter().any(|f| f == "gif"),
                    "{provider:?}/{model} 开启 GIF 时应包含 gif 输出格式"
                );
            }
            if provider == Provider::OpenAiCompat {
                if crate::capability_tables::is_openai_sunburst_or_flare(model) {
                    assert!(
                        cap.qualities.iter().any(|q| q == "ultra"),
                        "{model} 在 OpenAiCompat 下应提供包含 ultra 的完整质量表：{:?}",
                        cap.qualities
                    );
                } else {
                    assert!(
                        cap.qualities.is_empty(),
                        "OpenAiCompat 通用模型应留空 qualities 避免误杀中转站档位：{model}"
                    );
                }
            }
            // 空壳合并应完整升级为推荐能力
            assert_eq!(
                merge_missing_capability(&empty_shell_capability(), provider, model),
                cap
            );
        }

        // gpt-image-2.6-sunburst 满血推荐能力核验：24 尺寸 + 7 比例 1K/2K/4K + ultra 质量 + GIF/编辑
        for provider in [Provider::OpenAiCompat, Provider::OpenAi] {
            let cap = recommended_capability(provider, "gpt-image-2.6-sunburst");
            assert_eq!(cap.sizes.len(), 24, "{provider:?} 应包含 24 个完整尺寸");
            assert_eq!(cap.size_table.len(), 7, "{provider:?} 应包含 7 档比例表");
            assert_eq!(cap.size_table["16:9"]["4K"], "3840x2160");
            assert_eq!(cap.size_table["9:16"]["4K"], "2160x3840");
            assert!(cap.supports_custom_size);
            assert_eq!(cap.qualities, vec!["auto", "low", "medium", "high", "ultra"]);
            assert_eq!(cap.output_formats, vec!["png", "jpeg", "webp", "gif"]);
            assert!(cap.gif_support);
            assert!(cap.edit_support);
        }

        // 半空壳（仅设置了 edit_support / gif_support，sizes/size_table/qualities/output_formats 均空）
        // 必须按维度独立补齐，而不再因非 9 字段全空就放弃补全！
        let partial_shell = ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::new(),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: true,
            edit_support: true,
            edit_format: None,
            extra_body: None,
        };
        let healed = merge_missing_capability(
            &partial_shell,
            Provider::OpenAiCompat,
            "gpt-image-2.6-sunburst",
        );
        assert_eq!(healed.sizes.len(), 24);
        assert_eq!(healed.size_table.len(), 7);
        assert_eq!(healed.size_table["16:9"]["4K"], "3840x2160");
        assert!(healed.supports_custom_size);
        assert_eq!(healed.qualities, vec!["auto", "low", "medium", "high", "ultra"]);
        assert_eq!(healed.output_formats, vec!["png", "jpeg", "webp", "gif"]);
        assert!(healed.gif_support);
        assert!(healed.edit_support);

        // 显式非空配置必须保留用户开关与自定义尺寸表，仅补齐空 output_formats
        let explicit = ModelCapability {
            sizes: vec!["1024x1024".into()],
            size_table: BTreeMap::from([(
                "1:1".into(),
                BTreeMap::from([("1K".into(), "1024x1024".into())]),
            )]),
            supports_custom_size: false,
            qualities: vec!["1K".into()],
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        };
        let merged = merge_missing_capability(&explicit, Provider::OpenAiCompat, "custom-model");
        assert!(!merged.edit_support, "显式关闭的 edit_support 不应被改写");
        assert_eq!(merged.size_table, explicit.size_table);
        assert_eq!(merged.qualities, vec!["1K"]);
        assert_eq!(merged.output_formats, vec!["png", "jpeg", "webp"]);
    }
}