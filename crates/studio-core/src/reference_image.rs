//! 把外部来源解析成 provider 能吃的字节（照 `reference-image.ts` 转写）。
//!
//! ## 这一层为什么存在
//!
//! 现在的请求体直接收 base64（`studio_api::ImageInput`），解析责任推给了客户端。
//! 差别不只是少写几行：客户端解出来的字节**没人再验一遍** ——
//! 「JPEG 声明成 image/png」「把一段文本改名 .png」都能一路走到 provider，
//! 报错也要等到上游莫名其妙地拒绝。TS 那边是服务端自己解析，四种来源统一收口。
//!
//! ## 边界（谁不做什么）
//!
//! - **不发网络请求。** 下载是 `crate::ssrf_download` 的事（那层要做 SSRF 判定、
//!   IP 钉扎、不跟重定向）。要拿一个 URL 当参考图，先下载成字节再交给这里。
//!   本模块连 reqwest 都不引 —— 让「这里出不了网」是编译期事实，不是纪律。
//! - **不判张数。** 各渠道自限（dashscope 编辑 3 / ComfyUI 1 / 订阅 5 / 其余不限）
//!   在 `crate::max_reference_images`，由请求入口按 provider 判。
//!   理由见 lib.rs 的 validate_edit_inputs：DSH 的真实语义是「无全局上限、由 provider 自限」。
//! - **不判尺寸与可解码性。** 那是 `crate::validate_reference_image` 的活。
//!   这里若也解码一遍，就有两个上限、两份错误文案，迟早漂移。
//! - **不做选择器互斥**（source_path 与 source_paths 同时给）。那是 HTTP 参数层的事
//!   （对应 TS 的 mergeSelectors）。
//!
//! ## 与既有三个函数的关系（判断，不是描述）
//!
//! - `crate::sniff_image_mime` —— **复用，不重写**。全仓只该有一个嗅探器；
//!   两个就意味着两份签名表，将来加 AVIF/HEIC 只改一处，于是「同一张图，路径来源收、
//!   base64 来源拒」这种鬼故事必然发生。这里只加一层「字符串 → 枚举」的映射，
//!   因为需要单独区分 GIF（能嗅出来，但不能当参考图）。
//! - `crate::validate_reference_image` —— **互补，且它仍是唯一权威**。它做的是
//!   「类型 / 体积 / 可解码 / 像素尺寸」的最终判定，不管字节从哪来都必须过；
//!   本模块做的是「把四种来源变成字节」。类型与体积上的重叠是刻意的兜底：
//!   这一层能挡得更早、错误里能带上是哪个来源。测试
//!   `resolved_image_passes_the_shared_reference_validator` 就是这个断言的证明。
//! - `crate::validate_provider_image` —— **刻意不复用**。它判的是「provider 回来的成品图」：
//!   64 MiB、必须能解出尺寸、GIF 要数帧、错误码是 UpstreamError（意思「上游给的」）。
//!   参考图是**用户给的**，上限 16 MiB，错误必须是 InvalidRequest。
//!   拿它来判参考图，会把「用户传错了」报成「上游出错了」，而且 64 与 16 两个上限直接打架。
//!   共用的只有最底层那一个 sniff。

use std::borrow::Cow;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf, Prefix};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use studio_api::ApiError;

// ★ 单张上限直接引用 crate 根那个常量，不在这里再写一次 16 MiB。
//   「16 MiB 到底是多少」全仓只该有一处定义（lib.rs 的 MAX_REFERENCE_IMAGE_BYTES），
//   否则改一边、另一边悄悄留在旧值上。
use crate::{MAX_REFERENCE_IMAGE_BYTES, sniff_image_mime};

/// 单张参考图的字节上限，值来自 crate 根的同名常量（此处只是转出，不另定数）。
pub const MAX_REFERENCE_BYTES: usize = MAX_REFERENCE_IMAGE_BYTES;

// ─────────────────────────────── 类型 ───────────────────────────────

/// 参考图允许的位图类型。
///
/// 为什么不复用 `studio_api::OutputFormat`：那是「这次要输出什么」，
/// 里面含 `Gif`（生成专用）。拿它当「输入合法类型表」，
/// 会让「传一张 GIF 当参考图」看起来天经地义 —— 而五家渠道都不收。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageMediaType {
    Png,
    Jpeg,
    WebP,
    Gif,
}

impl ImageMediaType {
    pub fn as_mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::WebP => "image/webp",
            Self::Gif => "image/gif",
        }
    }

    /// GIF 能被嗅出来，但**不能当参考图**（理由见 `ensure_reference_format`）。
    pub fn is_reference_image(self) -> bool {
        !matches!(self, Self::Gif)
    }

    /// 把客户端/前缀里写的 MIME 串规范化。大小写与首尾空白一律不计 ——
    /// 声明串是人写的，`IMAGE/PNG` 不该因为大小写被判成另一种格式。
    fn from_mime(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" | "image/jpg" => Some(Self::Jpeg),
            "image/webp" => Some(Self::WebP),
            "image/gif" => Some(Self::Gif),
            _ => None,
        }
    }
}

/// 解析出来的结果：干净的字节 + **实测**的媒体类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    pub bytes: Vec<u8>,
    pub media_type: ImageMediaType,
}

impl ResolvedImage {
    /// 做 `ImageInput` 时**必须用这个值**，不要沿用客户端传来的原串。
    ///
    /// 这是个真实的接线坑：这里接受 `IMAGE/PNG` 并规范化，而
    /// `crate::validate_reference_image` 用的是严格相等 —— 沿用原串会在下一道门被拒，
    /// 报的还是「字节与类型不符」，查起来很绕。
    pub fn mime(&self) -> &'static str {
        self.media_type.as_mime()
    }
}

/// 一个参考图来源。
///
/// 对应 TS 的四种入口，但在 Rust 侧的落点不同：
///
/// | TS 的入口 | 这里 |
/// |---|---|
/// | 会话附件 `attachments.readImage(ref)` | `Bytes` —— 客户端已把附件解成 base64 发过来 |
/// | 本地 / 工作区路径 | `Path` |
/// | （TS 无）data URL | `Encoded` |
/// | （TS 无）裸 base64 | `Encoded` |
///
/// 「附件」在 Rust 侧没有独立来源，不是漏了：`ImageInput.bytes` 走的就是
/// serde 的 base64 解码（studio-api 的 `base64_bytes`），到这一层已经是字节。
#[derive(Debug, Clone, Copy)]
pub enum ImageSource<'a> {
    /// 已经是字节（请求体、下载回来的、画布导出的都算）。
    ///
    /// `declared_media_type`：`Some` = 调用方或客户端**声明**的类型，
    /// 必须与实测一致；`None` = 没有声明（例如刚从文件读出来的），只信实测。
    Bytes {
        bytes: &'a [u8],
        declared_media_type: Option<&'a str>,
    },
    /// 编码文本：`data:image/png;base64,...` 或裸 base64。
    ///
    /// 裸 base64 必须收，因为本仓的既有契约就是裸 base64（`ImageInput.bytes`）。
    /// 两者不会混淆：base64 字母表里没有 `:`，所以开头是 `data:` 必然是 data URL。
    Encoded(&'a str),
    /// 工作区内的路径（相对或绝对，但**解析后必须仍落在工作区内**）。
    Path(&'a str),
}

/// 一次解析的上下文。
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveContext<'a> {
    /// 工作区根。`Path` 来源必须有它，没有就报错 —— **绝不猜目录**。
    ///
    /// DSH 从 `agent.session.header.cwd` 拿根，我们没有这个概念
    /// （FUSION-TODO 第十一节 #10 已记：全仓 grep 无 workspace/cwd），
    /// 所以根是配置项 `workspaceRoot` / 环境变量 `CREATIVE_STUDIO_WORKSPACE`。
    /// 没配就如实拒绝：猜一个目录读文件，比报错糟糕得多。
    pub workspace_root: Option<&'a Path>,
    /// 多图**合计**的字节上限。
    ///
    /// ★ 数字的拥有者是调用方（请求入口用 48 MiB），这里只提供机制。
    /// 本模块不另定一个合计上限 —— 那与本模块不重定义 16 MiB 是同一条理由。
    pub max_total_bytes: Option<usize>,
}

// ─────────────────────────────── 入口 ───────────────────────────────

/// 解析单个来源。
pub fn resolve_image(
    source: ImageSource<'_>,
    context: &ResolveContext<'_>,
) -> Result<ResolvedImage, ApiError> {
    match source {
        ImageSource::Bytes {
            bytes,
            declared_media_type,
        } => resolve_bytes(bytes, declared_media_type),
        ImageSource::Encoded(text) => resolve_encoded(text),
        ImageSource::Path(path) => resolve_path(path, context.workspace_root),
    }
}

/// 解析多个来源（「多图合并」）。
///
/// - **保持调用方给的顺序**，不去重、不排序。顺序有意义：Google / DashScope 的多图参考
///   按下标与 prompt 对应，调换顺序等于让模型看错的那张（TS 用 `Promise.all` 同样保序）。
/// - **不判张数**（那是 `max_reference_images` 的事）；只判合计体积，且上限由调用方给。
/// - 任一张失败就整体失败 —— 不返回「部分成功」：编辑请求少一张参考图，
///   出的图就是错的，而用户不会知道少了哪张。
pub fn resolve_images(
    sources: &[ImageSource<'_>],
    context: &ResolveContext<'_>,
) -> Result<Vec<ResolvedImage>, ApiError> {
    if sources.is_empty() {
        return Err(ApiError::invalid("图生图至少需要 1 张参考图"));
    }
    let mut images = Vec::with_capacity(sources.len());
    let mut total = 0usize;
    for source in sources {
        let image = resolve_image(*source, context)?;
        total = total.saturating_add(image.bytes.len());
        if let Some(limit) = context.max_total_bytes {
            if total > limit {
                return Err(ApiError::invalid(format!(
                    "参考图合计不得超过 {}，当前已有 {}，请减少张数或压缩后重试",
                    describe_bytes(limit),
                    describe_bytes(total)
                )));
            }
        }
        images.push(image);
    }
    Ok(images)
}

/// 魔数嗅探：**只看字节，不看扩展名、不看客户端声明的类型。**
///
/// 直接复用 `crate::sniff_image_mime`，签名表只有那一份。
pub fn detect_media_type(bytes: &[u8]) -> Option<ImageMediaType> {
    match sniff_image_mime(bytes)? {
        "image/png" => Some(ImageMediaType::Png),
        "image/jpeg" => Some(ImageMediaType::Jpeg),
        "image/webp" => Some(ImageMediaType::WebP),
        "image/gif" => Some(ImageMediaType::Gif),
        _ => None,
    }
}

// ─────────────────────────────── 分支 ───────────────────────────────

fn resolve_bytes(
    bytes: &[u8],
    declared_media_type: Option<&str>,
) -> Result<ResolvedImage, ApiError> {
    check_single_file_size(bytes.len())?;
    let media_type = ensure_reference_format(bytes, "")?;
    if let Some(declared) = declared_media_type {
        let declared = ImageMediaType::from_mime(declared).ok_or_else(|| {
            ApiError::invalid(format!(
                "参考图声明的类型「{declared}」不在支持范围内：只接受 image/png、image/jpeg、image/webp"
            ))
        })?;
        ensure_declared_matches(declared, media_type, "声明的类型")?;
    }
    Ok(ResolvedImage {
        bytes: bytes.to_vec(),
        media_type,
    })
}

fn resolve_encoded(text: &str) -> Result<ResolvedImage, ApiError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ApiError::invalid("参考图的 base64 / data URL 是空串"));
    }
    // base64 字母表里没有 ':'，所以开头能对上 data: 的必然是 data URL，不是误判。
    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return decode_data_url(trimmed);
    }
    decode_base64(trimmed)
}

fn decode_data_url(value: &str) -> Result<ResolvedImage, ApiError> {
    let Some(comma) = value.find(',') else {
        return Err(ApiError::invalid(
            "data URL 缺少逗号：正确形状是 data:<类型>;base64,<载荷>",
        ));
    };
    let Some(meta) = value.get(5..comma) else {
        return Err(ApiError::invalid("data URL 的形状不合法：data:<类型>;base64,<载荷>"));
    };
    let payload = &value[comma + 1..];

    // meta = 类型 + 若干参数，其中**必须**有 base64。
    let mut parts = meta.split(';');
    let declared_raw = parts.next().unwrap_or("").trim();
    let mut is_base64 = false;
    for part in parts {
        if part.trim().eq_ignore_ascii_case("base64") {
            is_base64 = true;
        }
        // 其余参数（charset=... 等）忽略：位图没有真正的 charset，
        // 它通常是某些导出工具的习惯写法，为它报错只会把人卡在莫名其妙的地方。
    }
    if !is_base64 {
        return Err(ApiError::invalid(
            "data URL 只收 ;base64 形式：URL-encoded 会把二进制弄坏，我们不猜它的原意",
        ));
    }
    if declared_raw.eq_ignore_ascii_case("image/svg+xml") {
        return Err(svg_rejected());
    }
    let declared = ImageMediaType::from_mime(declared_raw).ok_or_else(|| {
        ApiError::invalid(format!(
            "data URL 声明的类型「{declared_raw}」不是参考图能用的位图：只接受 image/png、image/jpeg、image/webp"
        ))
    })?;
    let image = decode_base64(payload)?;
    // 前缀只是「声称」。真实类型以解出来之后的魔数为准 —— 一条 data:image/png
    // 里塞进 JPEG 字节，在这里就得露馅，而不是等 provider 报个看不懂的错。
    ensure_declared_matches(declared, image.media_type, "data URL 里写的类型")?;
    Ok(image)
}

fn decode_base64(payload: &str) -> Result<ResolvedImage, ApiError> {
    // 允许换行 / 空格：base64 常被折行（JSON、邮件、复制粘贴都会带）。
    let compact: Cow<'_, str> = if payload.chars().any(|ch| ch.is_ascii_whitespace()) {
        Cow::Owned(
            payload
                .chars()
                .filter(|ch| !ch.is_ascii_whitespace())
                .collect(),
        )
    } else {
        Cow::Borrowed(payload)
    };
    if compact.is_empty() {
        return Err(ApiError::invalid("参考图的 base64 载荷是空的"));
    }
    // 先按长度估一遍：不估的话，一个 100 MB 的串会先解成 75 MB 才被判超大 ——
    // 内存已经花掉了，护栏等于没装。这个 4/3 + 8 的估法与 image_adapters 里
    // 处理 Google 返回时用的是同一形状（那边是 64 MiB，这边是 16 MiB）。
    if compact.len() > MAX_REFERENCE_BYTES.saturating_mul(4) / 3 + 8 {
        // 这里报「载荷太长」而不是复用 too_large()：此刻还没解码，
        // 手里只有长度估算，说「当前 16.0 MiB」会和上限撞成一句废话。
        return Err(ApiError::invalid(format!(
            "参考图的 base64 载荷有 {} 个字符，解码后必然超过单张上限 {}：请先压缩再传",
            compact.len(),
            describe_bytes(MAX_REFERENCE_BYTES)
        )));
    }
    let bytes = BASE64.decode(compact.as_bytes()).map_err(|_| {
        if compact.contains('-') || compact.contains('_') {
            ApiError::invalid("参考图的 base64 里出现了 - 或 _：那是 base64url，请改用标准 base64")
        } else {
            ApiError::invalid("参考图的 base64 解不开：请检查是否被截断或混入了非法字符")
        }
    })?;
    check_single_file_size(bytes.len())?;
    let media_type = ensure_reference_format(&bytes, "base64 解出来的内容")?;
    Ok(ResolvedImage { bytes, media_type })
}

fn resolve_path(requested: &str, workspace_root: Option<&Path>) -> Result<ResolvedImage, ApiError> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(ApiError::invalid("参考图路径是空串"));
    }
    let Some(root) = workspace_root else {
        return Err(ApiError::invalid(
            "读取本地参考图需要先配置工作区（workspaceRoot，或环境变量 CREATIVE_STUDIO_WORKSPACE）；\
             未配置时直接拒绝，不去猜一个目录",
        ));
    };
    // 根先取真实路径：后面所有判定都以它为准，否则「根里带 ..」或「根本身是链接」
    // 会让包含判定在词法层就给出错误结论。
    let root = fs::canonicalize(root)
        .map_err(|_| ApiError::invalid("工作区根不可用（不存在或没有访问权限）"))?;

    let requested_path = Path::new(requested);
    // 词法层先拒 ..：不问它能解析到哪，直接不收。比「解析后再判断」更直白，
    // 也让错误信息说得清「你写了 ..」。
    if requested_path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ApiError::invalid(format!(
            "参考图路径不能包含 ..（会跑出工作区）：{requested}"
        )));
    }
    // 盘符路径放行、交给下面的包含判定；其余前缀（\\?\、\\.\、UNC 共享、设备命名空间）
    // 一律拒 —— 那几个能表达「设备」和「另一台机器」，不是工作区里该有的东西。
    // 未确认：若将来工作区要放在 UNC 共享上，这条需要放宽。
    if let Some(Component::Prefix(prefix)) = requested_path.components().next() {
        if !matches!(prefix.kind(), Prefix::Disk(_)) {
            return Err(ApiError::invalid(format!(
                "参考图路径只能是本机盘符路径（不接受设备名或网络共享）：{requested}"
            )));
        }
    }

    let candidate = if requested_path.is_absolute() {
        PathBuf::from(requested_path)
    } else {
        root.join(requested_path)
    };
    let real = fs::canonicalize(&candidate)
        .map_err(|_| ApiError::invalid(format!("找不到参考图文件：{requested}")))?;
    // 真正的防线在这一句：词法上在工作区内的路径，解析后可能指向外面
    // （符号链接、目录联接都做得到）。TS 那边同样做 lexical + realpath 双重包含判定。
    if !real.starts_with(&root) {
        return Err(ApiError::invalid(format!(
            "参考图路径解析后跑出了工作区：{requested}"
        )));
    }
    let metadata = fs::metadata(&real)
        .map_err(|_| ApiError::invalid(format!("参考图不可读：{requested}")))?;
    if !metadata.is_file() {
        return Err(ApiError::invalid(format!(
            "参考图路径不是文件（目录、设备等一律不收）：{requested}"
        )));
    }
    if metadata.len() > MAX_REFERENCE_BYTES as u64 {
        return Err(too_large(metadata.len() as usize));
    }
    let file = fs::File::open(&real)
        .map_err(|_| ApiError::invalid(format!("参考图打不开：{requested}")))?;
    // stat 与 read 之间文件可能长大，所以按「上限 + 1」读，多出来的那 1 字节就是证据。
    // 只信 stat 的写法在高并发写同一个文件时会读进一整块内存。
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_REFERENCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ApiError::invalid(format!("读取参考图失败：{requested}")))?;
    check_single_file_size(bytes.len())?;
    let media_type = ensure_reference_format(&bytes, &format!("文件 {requested}"))?;
    Ok(ResolvedImage { bytes, media_type })
}

// ─────────────────────────────── 判定 ───────────────────────────────

/// 体积判定。数字来自 crate 根的常量，与 `validate_reference_image` 是同一处。
fn check_single_file_size(len: usize) -> Result<(), ApiError> {
    if len == 0 {
        return Err(ApiError::invalid("参考图是空字节（0 字节的文件不算图片）"));
    }
    if len > MAX_REFERENCE_BYTES {
        return Err(too_large(len));
    }
    Ok(())
}

fn too_large(actual: usize) -> ApiError {
    // 实际值用**字节数**而不是 MiB：上限正好是 16 MiB，
    // 超出一个字节时两边都会被格式化成「16.0 MiB」，读起来像在说废话。
    ApiError::invalid(format!(
        "单张参考图不得超过 {}（当前 {actual} 字节）：这是防内存爆的硬上限，请压缩或换小图",
        describe_bytes(MAX_REFERENCE_BYTES)
    ))
}

/// 类型判定：只认嗅出来的位图，且 GIF 不算参考图。
fn ensure_reference_format(bytes: &[u8], label: &str) -> Result<ImageMediaType, ApiError> {
    let label = if label.is_empty() {
        String::new()
    } else {
        format!("{label} ")
    };
    let Some(media_type) = detect_media_type(bytes) else {
        return Err(ApiError::invalid(format!(
            "{label}不是受支持的参考图：只收 PNG / JPEG / WebP 的位图字节。\
             SVG 也不算 —— 它是能装 <script> 与外部实体的 XML 文档，\
             收进来等于把一个可被执行的文档塞进图片通道"
        )));
    };
    if !media_type.is_reference_image() {
        return Err(ApiError::invalid(format!(
            "{label}是 GIF：GIF 只用于生成输出（见编辑路径对 outputFormat 的限制），不能当参考图"
        )));
    }
    Ok(media_type)
}

fn ensure_declared_matches(
    declared: ImageMediaType,
    actual: ImageMediaType,
    label: &str,
) -> Result<(), ApiError> {
    if declared == actual {
        return Ok(());
    }
    Err(ApiError::invalid(format!(
        "{label}是 {}，但字节实际是 {}：类型一律以字节为准，请改声明或换图",
        declared.as_mime(),
        actual.as_mime()
    )))
}

fn svg_rejected() -> ApiError {
    ApiError::invalid(
        "SVG 不能当参考图：它是能装 <script> 与外部实体的 XML 文档，不是位图。\
         需要 svg 的画面请先栅格化成 PNG 再传",
    )
}

fn describe_bytes(bytes: usize) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else {
        format!("{bytes} 字节")
    }
}

// ─────────────────────────────── 测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png() -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([220, 40, 40, 255]));
        let mut out = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("编码 1x1 PNG");
        out
    }

    fn jpeg_magic() -> Vec<u8> {
        // 只需要魔数：判定发生在嗅探层，不解码。
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
        bytes.extend_from_slice(&[0u8; 32]);
        bytes
    }

    fn webp_magic() -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&[0u8; 4]);
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(&[0u8; 16]);
        bytes
    }

    fn gif_magic() -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&[0u8; 16]);
        bytes
    }

    fn svg_bytes() -> Vec<u8> {
        br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#.to_vec()
    }

    fn ctx_without_root() -> ResolveContext<'static> {
        ResolveContext::default()
    }

    /// 一个自带清理的临时工作区。
    struct TempWorkspace {
        root: PathBuf,
    }

    impl TempWorkspace {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("studio-ref-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&root).expect("建临时工作区");
            Self { root }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.root.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("建子目录");
            }
            fs::write(&path, bytes).expect("写测试文件");
            path
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    // ── 媒体类型判定 ──

    #[test]
    fn detection_uses_magic_bytes_only() {
        assert_eq!(detect_media_type(&tiny_png()), Some(ImageMediaType::Png));
        assert_eq!(detect_media_type(&jpeg_magic()), Some(ImageMediaType::Jpeg));
        assert_eq!(detect_media_type(&gif_magic()), Some(ImageMediaType::Gif));
        assert_eq!(detect_media_type(&webp_magic()), Some(ImageMediaType::WebP));
        // SVG 是文本，嗅不出位图魔数 —— 这就是「SVG 不算图片」最底层的那道闸。
        assert_eq!(detect_media_type(&svg_bytes()), None);
        // 扩展名/文件名不参与判定，这里根本没有名字可看：同样的 PNG 字节，
        // 换个名字交给 detect 结果不变（见 path_source_ignores_extension 的整链路证明）。
        assert_eq!(detect_media_type(b"not an image at all"), None);
    }

    #[test]
    fn gif_is_detected_but_rejected_as_a_reference() {
        let error = resolve_image(
            ImageSource::Bytes {
                bytes: &gif_magic(),
                declared_media_type: Some("image/gif"),
            },
            &ctx_without_root(),
        )
        .expect_err("GIF 不该被收成参考图");
        assert!(error.message.contains("GIF"), "{}", error.message);
    }

    #[test]
    fn svg_is_rejected_with_a_reason() {
        // 先绑定：数组字面量里直接放 &临时() 会让借用的寿命变得依赖整条语句，
        // 换个编译器版本就可能报 E0716。绑一下最省事。
        let svg = svg_bytes();
        for source in [
            ImageSource::Bytes {
                bytes: &svg,
                declared_media_type: Some("image/svg+xml"),
            },
            ImageSource::Encoded("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="),
        ] {
            let error = resolve_image(source, &ctx_without_root()).expect_err("SVG 不该被收");
            assert!(error.message.contains("SVG"), "{}", error.message);
        }
    }

    #[test]
    fn empty_bytes_are_rejected() {
        let error = resolve_image(
            ImageSource::Bytes {
                bytes: &[],
                declared_media_type: Some("image/png"),
            },
            &ctx_without_root(),
        )
        .expect_err("空字节不是图片");
        assert!(error.message.contains("空"), "{}", error.message);
    }

    // ── 已经是字节的来源 ──

    #[test]
    fn declared_type_must_match_the_bytes() {
        let png = tiny_png();
        let ok = resolve_image(
            ImageSource::Bytes {
                bytes: &png,
                declared_media_type: Some("image/png"),
            },
            &ctx_without_root(),
        )
        .expect("PNG 声明 PNG 应当通过");
        assert_eq!(ok.mime(), "image/png");

        let error = resolve_image(
            ImageSource::Bytes {
                bytes: &png,
                declared_media_type: Some("image/jpeg"),
            },
            &ctx_without_root(),
        )
        .expect_err("声明 JPEG、实际 PNG 应当被拒");
        assert!(error.message.contains("image/jpeg"), "{}", error.message);

        let error = resolve_image(
            ImageSource::Bytes {
                bytes: &jpeg_magic(),
                declared_media_type: Some("image/png"),
            },
            &ctx_without_root(),
        )
        .expect_err("声明 PNG、实际 JPEG 应当被拒");
        assert!(error.message.contains("image/png"), "{}", error.message);
    }

    #[test]
    fn declared_type_is_normalized_before_comparison() {
        let png = tiny_png();
        let image = resolve_image(
            ImageSource::Bytes {
                bytes: &png,
                declared_media_type: Some("  IMAGE/PNG "),
            },
            &ctx_without_root(),
        )
        .expect("大小写与空白不该改变格式的含义");
        // 输出一定是规范写法的 mime —— 调用方用它回填 ImageInput，下一道门才不会误拒。
        assert_eq!(image.mime(), "image/png");
    }

    #[test]
    fn undeclared_bytes_trust_the_sniffed_type() {
        let png = tiny_png();
        let image = resolve_image(
            ImageSource::Bytes {
                bytes: &png,
                declared_media_type: None,
            },
            &ctx_without_root(),
        )
        .expect("没有声明时按实测类型收");
        assert_eq!(image.media_type, ImageMediaType::Png);
    }

    // ── base64 / data URL ──

    #[test]
    fn bare_base64_is_accepted_and_sniffed() {
        let encoded = BASE64.encode(tiny_png());
        let image = resolve_image(ImageSource::Encoded(&encoded), &ctx_without_root())
            .expect("裸 base64 是本仓的既有契约，必须收");
        assert_eq!(image.media_type, ImageMediaType::Png);
        assert!(image.bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn data_url_is_judged_by_its_bytes_not_its_label() {
        let png_url = format!("data:image/png;base64,{}", BASE64.encode(tiny_png()));
        let image = resolve_image(ImageSource::Encoded(&png_url), &ctx_without_root())
            .expect("声明的类型与字节一致时通过");
        assert_eq!(image.media_type, ImageMediaType::Png);

        // 前缀写着 png，字节却是 jpeg —— 这正是「只验前缀」会漏掉的那种。
        let lying = format!("data:image/png;base64,{}", BASE64.encode(jpeg_magic()));
        let error = resolve_image(ImageSource::Encoded(&lying), &ctx_without_root())
            .expect_err("前缀与字节不符应当被拒");
        assert!(error.message.contains("data URL"), "{}", error.message);
    }

    #[test]
    fn data_url_requires_the_base64_form() {
        let raw = "data:image/png,%89PNG%0D%0A";
        let error = resolve_image(ImageSource::Encoded(raw), &ctx_without_root())
            .expect_err("非 base64 的 data URL 不收");
        assert!(error.message.contains("base64"), "{}", error.message);

        let no_comma = "data:image/png;base64";
        let error = resolve_image(ImageSource::Encoded(no_comma), &ctx_without_root())
            .expect_err("缺少载荷分隔符应当被拒");
        assert!(error.message.contains("逗号"), "{}", error.message);
    }

    #[test]
    fn base64_whitespace_is_tolerated() {
        let encoded = BASE64.encode(tiny_png());
        let wrapped: String = encoded
            .as_bytes()
            .chunks(24)
            .map(|chunk| std::str::from_utf8(chunk).unwrap().to_owned() + "\n")
            .collect();
        let image = resolve_image(ImageSource::Encoded(&wrapped), &ctx_without_root())
            .expect("折行的 base64 应当能解开");
        assert_eq!(image.media_type, ImageMediaType::Png);
    }

    #[test]
    fn oversized_base64_is_rejected_before_decoding() {
        // 只造一个「长度就已经超了」的串，不必真的编码 16 MiB 图片。
        let huge = "A".repeat(MAX_REFERENCE_BYTES / 3 * 4 + 64);
        let error = resolve_image(ImageSource::Encoded(&huge), &ctx_without_root())
            .expect_err("长度预估就该拦下");
        assert!(error.message.contains("上限"), "{}", error.message);
    }

    #[test]
    fn single_file_over_sixteen_mib_is_rejected() {
        let oversized = vec![0u8; MAX_REFERENCE_BYTES + 1];
        let error = resolve_image(
            ImageSource::Bytes {
                bytes: &oversized,
                declared_media_type: Some("image/png"),
            },
            &ctx_without_root(),
        )
        .expect_err("超过 16 MiB 应当被拒");
        assert!(error.message.contains("16.0 MiB"), "{}", error.message);
    }

    // ── 本地路径 ──

    #[test]
    fn path_source_reads_a_file_inside_the_workspace() {
        let workspace = TempWorkspace::new();
        workspace.write("ref.png", &tiny_png());

        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let by_relative = resolve_image(ImageSource::Path("ref.png"), &context)
            .expect("工作区内的相对路径应当能读");
        assert_eq!(by_relative.media_type, ImageMediaType::Png);
        assert_eq!(by_relative.bytes, tiny_png());

        let absolute = workspace.root.join("ref.png");
        let by_absolute = resolve_image(
            ImageSource::Path(absolute.to_str().expect("临时路径是 UTF-8")),
            &context,
        )
        .expect("工作区内的绝对路径同样应当能读");
        assert_eq!(by_absolute.media_type, ImageMediaType::Png);
    }

    #[test]
    fn path_source_ignores_the_file_extension() {
        let workspace = TempWorkspace::new();
        // 一张真 PNG 起名 .txt：判定只看魔数，扩展名不参与。
        workspace.write("actually-a-png.txt", &tiny_png());
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let image = resolve_image(ImageSource::Path("actually-a-png.txt"), &context)
            .expect("扩展名不该影响判定");
        assert_eq!(image.media_type, ImageMediaType::Png);
    }

    #[test]
    fn path_source_rejects_traversal_and_outside_files() {
        let workspace = TempWorkspace::new();
        workspace.write("ref.png", &tiny_png());
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };

        let error = resolve_image(ImageSource::Path("../ref.png"), &context)
            .expect_err(".. 一律拒");
        assert!(error.message.contains(".."), "{}", error.message);

        // 换一个真实存在、但不在工作区里的文件：证明拦住它的是包含判定，
        // 而不是「文件不存在」这种碰巧的错误。
        let outside = TempWorkspace::new();
        let outside_file = outside.write("outside.png", &tiny_png());
        let error = resolve_image(
            ImageSource::Path(outside_file.to_str().expect("临时路径是 UTF-8")),
            &context,
        )
        .expect_err("工作区外的绝对路径应当被拒");
        assert!(error.message.contains("工作区"), "{}", error.message);
    }

    #[test]
    fn path_source_requires_a_configured_workspace_root() {
        let error = resolve_image(
            ImageSource::Path("ref.png"),
            &ResolveContext::default(),
        )
        .expect_err("没有工作区根时不许猜目录");
        assert!(error.message.contains("工作区"), "{}", error.message);
    }

    #[test]
    fn path_source_rejects_directories() {
        let workspace = TempWorkspace::new();
        fs::create_dir_all(workspace.root.join("sub")).expect("建子目录");
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let error = resolve_image(ImageSource::Path("sub"), &context)
            .expect_err("目录不是文件");
        assert!(error.message.contains("不是文件"), "{}", error.message);
    }

    #[test]
    #[cfg(windows)]
    fn path_source_rejects_device_prefixes() {
        let workspace = TempWorkspace::new();
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let error = resolve_image(ImageSource::Path(r"\\.\pipe\studio-ref"), &context)
            .expect_err("设备命名空间一律不收");
        assert!(error.message.contains("盘符"), "{}", error.message);
    }

    // ── 多图合并 ──

    #[test]
    fn resolve_images_keeps_caller_order() {
        let workspace = TempWorkspace::new();
        let first = tiny_png();
        workspace.write("first.png", &first);
        workspace.write("second.png", &tiny_png());
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let images = resolve_images(
            &[
                ImageSource::Path("first.png"),
                ImageSource::Path("second.png"),
            ],
            &context,
        )
        .expect("两张都合法");
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].bytes, first);
    }

    #[test]
    fn resolve_images_rejects_an_empty_list() {
        let error = resolve_images(&[], &ResolveContext::default())
            .expect_err("0 张参考图不能算一次编辑");
        assert!(error.message.contains("至少"), "{}", error.message);
    }

    #[test]
    fn total_bytes_limit_is_enforced_across_images() {
        let png = tiny_png();
        // 上限由调用方给（请求入口用 48 MiB），这里用一个很小的值证明机制生效。
        let context = ResolveContext {
            workspace_root: None,
            max_total_bytes: Some(10),
        };
        let error = resolve_images(
            &[
                ImageSource::Bytes {
                    bytes: &png,
                    declared_media_type: Some("image/png"),
                },
                ImageSource::Bytes {
                    bytes: &png,
                    declared_media_type: Some("image/png"),
                },
            ],
            &context,
        )
        .expect_err("合计超过上限应当被拒");
        assert!(error.message.contains("合计"), "{}", error.message);
    }

    // ── 与既有判定的关系（这条就是「互补」的证明） ──

    #[test]
    fn resolved_image_passes_the_shared_reference_validator() {
        use studio_api::ImageInput;

        let workspace = TempWorkspace::new();
        workspace.write("ref.png", &tiny_png());
        let context = ResolveContext {
            workspace_root: Some(&workspace.root),
            max_total_bytes: None,
        };
        let resolved = resolve_image(ImageSource::Path("ref.png"), &context).expect("解析应当成功");

        // 本模块只保证「类型 + 体积」；尺寸与可解码性仍由 lib.rs 的公共校验负责。
        // 用它回填 ImageInput（尤其是 mime 用 resolved.mime()），必须一次过 ——
        // 过不了就说明两处判定已经开始分叉。
        let input = ImageInput {
            filename: "ref.png".into(),
            media_type: resolved.mime().into(),
            bytes: resolved.bytes.clone(),
        };
        crate::validate_reference_image(&input).expect("解析结果必须能通过公共校验");
    }
}
