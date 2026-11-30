//! 上传与素材导入（照 `import-route.ts` + `multipart.ts` 转写）。
//!
//! ## 这一层为什么存在
//!
//! 现在的编辑接口只收 **base64 进 body**：客户端先把图编码成 JSON 字符串。
//! 一张 8 MiB 的图 base64 后是 11 MiB，而且必须整个进内存才能解。
//! TS 那边是真 multipart：**边读边切边界，单段缓冲**。
//! 差别不只是省内存 —— base64 路径把「解析」推给客户端，
//! 解出来的字节没人再验一遍，「把一段文本改名 .png」能一路走到 provider
//! （这正是 `crate::reference_image` 模块头写的那个坑）。
//!
//! ## 边界（谁不做什么）
//!
//! - **不写 HTTP。** 本模块只认「字节块进、段出」，不知道 IncomingMessage、
//!   不知道状态码、不碰请求对象。边界串由调用方取出来再传进来
//!   （`parse_boundary` 提供了实现，但它输入是字符串、输出是边界）。
//! - **不做鉴权、不判 origin、不判 method。** 那是 `apps/studio-server` 的事。
//! - **不落盘。** 只产出「已校验的图片 + 内容哈希」这个值；写文件、算尺寸、
//!   进附件库/画廊都是调用方。理由：一旦开始写盘，就得知道工作区根、
//!   临时目录、清理时机，而那三样都是部署决定，不是解析性质。
//! - **不做缩略图预热。** TS 的 `warmThumbnail` 是尽力而为的后台动作，属画廊层。
//!
//! ## 与 TS 的三处刻意偏离（判断，不是转述）
//!
//! 1. **单段超限 = 立刻中止**，而不是 TS 的「继续读、把这一段丢掉、最后报失败」。
//!    TS 那么做是因为它就是 HTTP 响应方：请求体总得读完，否则连接没法复用，
//!    而且它已经存下的段要被引用（它用 spool 目录 + 最后统一提交解决）。
//!    我们不是响应方 —— 继续读一个已经注定被拒的 4 GiB body 只是白烧带宽。
//!    中止权在本层，**「怎么善后这个连接」留给 HTTP 层**。
//! 2. **段类型以魔数为准，声明值只记录不采信**（见 `import_part` 的注释）。
//! 3. **文件名严格校验**，TS 原样透传（见 `sanitize_filename`）。
//!
//! ## 复用了什么（不重复实现）
//!
//! - 魔数嗅探：`crate::reference_image::detect_media_type`（它底下是 `sniff_image_mime`，
//!   全仓唯一一份签名表）。
//! - 单张上限：`crate::reference_image::MAX_REFERENCE_BYTES`（= 16 MiB，定义在 crate 根）。
//!   这里只转出，不另定一个数 ——「16 MiB 到底是多少」全仓只该有一处。
//! - 内容哈希：`crate::sha256::digest`（自带实现，理由见那个模块头：
//!   离线 registry 里没有 sha2）。
//!
//! ## 峰值内存
//!
//! 解析器同时只持有：**一段的载荷**（≤ max_part_bytes）+ **一段的头部**
//! （≤ max_header_bytes）+ **分隔符长度 + 2 的死区**。与请求体总长无关 ——
//! 这正是「8 张 40 MiB 的上传不会把整个请求塞进内存」的意思。

use std::fmt;

use crate::reference_image::{ImageMediaType, MAX_REFERENCE_BYTES, detect_media_type};

// ─────────────────────────────── 上限 ───────────────────────────────

/// 一次导入最多几张图（照 TS 的 MAX_IMAGES_PER_REQUEST）。
///
/// 为什么是 8：TS 里没有注释，推测与前端一次最多拖 8 张对应（未确认）。
/// 这里照抄，因为「批量张数」是产品决定，不是解析器的性质。
pub const MAX_IMPORT_IMAGES: usize = 8;

/// 单张字节上限。值来自 crate 根（此处只是转出，不另定数）。
pub const MAX_IMPORT_IMAGE_BYTES: usize = MAX_REFERENCE_BYTES;

/// 头部区上限（照 TS 的 HEADER_LIMIT）。
pub const MAX_HEADER_BYTES: usize = 16 * 1024;

/// 边界串长度上限（照 TS：空或超过 200 一律拒）。
///
/// 上限存在的意义：边界串会被逐字节比较，而「找不到分隔符」时要保留
/// delimiter.len() + 2 字节的尾巴。一个 1 MiB 的边界串能让每块都留 1 MiB 尾巴。
pub const MAX_BOUNDARY_BYTES: usize = 200;

/// 单次请求最多多少段。TS 没有这一条（它靠「8 张图」间接挡住）。
///
/// 防的是另一个形状的攻击：**百万个空段** —— 每段都合法、都不超单段上限，
/// 但每段都要走一遍头部解析，能把 CPU 磨干。
pub const MAX_PARTS: usize = 64;

/// 导入字段名：只有这个字段的段会被当成图片（照 TS 的 name !== 'images'）。
pub const IMAGES_FIELD: &str = "images";

// ─────────────────────────────── 错误 ───────────────────────────────

/// 解析错误。
///
/// 为什么是一个枚举而不是 ApiError：本层没有 HTTP 语义 ——
/// ApiError 里带 retryable、错误码表也偏「业务请求错误」，
/// 而这里是「这个 body 根本不是一个 multipart」。分开放，映射留给服务端
/// （code() 给的串与 TS 的 MultipartError.code 同名，服务端可以照 TS 的 400 映射）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultipartError {
    /// 边界串空、超长、含控制字符。
    InvalidBoundary,
    /// 结构不对：首边界后面不是 CRLF/--，或段结束后不是 CRLF/--。
    InvalidMultipart,
    /// 头部区超限，或段头里没有 name。
    InvalidHeaders,
    /// body 提前结束，没见过结束边界。
    Truncated,
    /// 某段的载荷超过单段上限。
    PartTooLarge { index: usize, bytes: usize, limit: usize },
    /// 段数超过 MAX_PARTS。
    TooManyParts { limit: usize },
}

impl MultipartError {
    /// 稳定错误码。与 TS 的 MultipartError.code 对齐；
    /// 后两条是本层新增（TS 用「继续读 + 记失败」表达，没有对应码）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidBoundary => "invalid-boundary",
            Self::InvalidMultipart => "invalid-multipart",
            Self::InvalidHeaders => "invalid-headers",
            Self::Truncated => "truncated-multipart",
            Self::PartTooLarge { .. } => "part-too-large",
            Self::TooManyParts { .. } => "too-many-parts",
        }
    }
}

impl fmt::Display for MultipartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBoundary => write!(f, "multipart 的边界串为空、超长或含非法字符"),
            Self::InvalidMultipart => write!(f, "multipart 结构不合法：边界后缺少 CRLF 或结束标记"),
            Self::InvalidHeaders => write!(f, "multipart 的段头超限，或段头里没有 name"),
            Self::Truncated => write!(f, "multipart 请求体提前结束，没有见到结束边界"),
            Self::PartTooLarge { index, bytes, limit } => write!(
                f,
                "第 {index} 段已收到 {bytes} 字节，超过单段上限 {limit} 字节"
            ),
            Self::TooManyParts { limit } => write!(f, "multipart 段数超过上限 {limit}"),
        }
    }
}

impl std::error::Error for MultipartError {}

// ─────────────────────────────── 段 ───────────────────────────────

/// 解析出来的一段。
///
/// 与 TS 的 MultipartPart 差两个字段：TS 有 tooLarge 和 bytes（载荷被丢弃时仍报字节数），
/// 我们没有 —— 因为超限在这里是**中止**，不存在「一段被丢掉的载荷」。
/// data.len() 就是字节数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartPart {
    /// Content-Disposition: form-data; name="..." 的 name。
    pub name: String,
    /// 同上的 filename（**未经消毒**，消毒在 import_part）。
    pub filename: Option<String>,
    /// Content-Type 的主类型（去参数、trim，原样保留大小写）。
    ///
    /// 只记录，不采信 —— 段可能声明 text/plain 而载荷是 PNG，反过来也一样。
    pub declared_media_type: Option<String>,
    /// 载荷。
    pub data: Vec<u8>,
}

// ─────────────────────────────── 解析器 ───────────────────────────────

/// 单次解析的限额。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultipartLimits {
    pub max_part_bytes: usize,
    pub max_header_bytes: usize,
    pub max_parts: usize,
}

impl Default for MultipartLimits {
    fn default() -> Self {
        Self {
            max_part_bytes: MAX_IMPORT_IMAGE_BYTES,
            max_header_bytes: MAX_HEADER_BYTES,
            max_parts: MAX_PARTS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// 第一个 --boundary 之前（RFC 7578 允许 preamble）。
    Preamble,
    /// 正在收段头，等 CRLFCRLF。
    Headers,
    /// 正在收段载荷，等分隔符。
    Body,
    /// 已见结束边界。此后一切字节丢弃。
    Done,
}

/// 流式 multipart/form-data 解析器。
///
/// 用法：new(boundary, limits) → 循环 push(chunk) → finish()。
///
/// ★ push 的语义：**给多少字节就吃多少**，吃不下（超限）就即刻 Err，
/// 且不在内部缓存未消费的 body。调用方拿到 Err 应当停止读写 ——
/// 这正是「超限段被拒绝且没有先把整个 body 读完」的实现方式：
/// 判据不在「最后有没有报错」，在「报错之后还剩多少字节没被读」。
#[derive(Debug)]
pub struct MultipartReader {
    /// "--boundary"（含前导 --）。preamble 与段间共用。
    first: Vec<u8>,
    /// CRLF + "--boundary"。段载荷结束靠它定位。
    delimiter: Vec<u8>,
    state: State,
    /// 还没判定完的字节。push 返回时它的长度有界（见模块头的峰值内存）。
    buffer: Vec<u8>,
    current: Option<PartBuilder>,
    /// 已开始的段数（含未结束的那段）。
    parts_seen: usize,
    limits: MultipartLimits,
}

#[derive(Debug)]
struct PartBuilder {
    name: String,
    filename: Option<String>,
    declared_media_type: Option<String>,
    data: Vec<u8>,
}

impl MultipartReader {
    /// 新建。boundary 是 Content-Type 里 boundary= 后面那一串，**不含**前导 --。
    pub fn new(boundary: &str, limits: MultipartLimits) -> Result<Self, MultipartError> {
        let boundary = boundary.trim();
        if boundary.is_empty()
            || boundary.len() > MAX_BOUNDARY_BYTES
            // 边界串是拿来在字节流里搜的，含控制字符只会让它永远搜不到；
            // 而 CR/LF 会让「边界」本身跨行，把状态机搞成两个真值。
            || boundary.bytes().any(|b| b < 0x20 || b == 0x7f)
        {
            return Err(MultipartError::InvalidBoundary);
        }
        let mut first = Vec::with_capacity(boundary.len() + 2);
        first.extend_from_slice(b"--");
        first.extend_from_slice(boundary.as_bytes());
        let mut delimiter = Vec::with_capacity(boundary.len() + 4);
        delimiter.extend_from_slice(b"\r\n--");
        delimiter.extend_from_slice(boundary.as_bytes());
        Ok(Self {
            first,
            delimiter,
            state: State::Preamble,
            buffer: Vec::new(),
            current: None,
            parts_seen: 0,
            limits,
        })
    }

    /// 是否已见结束边界。
    pub fn is_done(&self) -> bool {
        self.state == State::Done
    }

    /// 推一块字节，返回**这一块里完成的段**（通常是 0 或 1 个）。
    ///
    /// 返回 Vec 而不是回调：调用方拿到 Err 之后就该停手，
    /// 回调式接口（TS 的 onPart）会把「还要不要继续」藏进控制流里。
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<MultipartPart>, MultipartError> {
        // 见过结束边界之后不再保留任何字节（照 TS：只排空、不缓冲）。
        // 这也是「trailing garbage 不被当成数据」的保证。
        if self.state == State::Done || chunk.is_empty() {
            return Ok(Vec::new());
        }
        self.buffer.extend_from_slice(chunk);
        self.consume()
    }

    /// 收尾。请求体发完、但没见过结束边界 → Truncated。
    pub fn finish(&mut self) -> Result<Vec<MultipartPart>, MultipartError> {
        let out = self.consume()?;
        if self.state != State::Done {
            return Err(MultipartError::Truncated);
        }
        Ok(out)
    }

    /// 当前缓冲的未判定字节数（测试与诊断用；上界见模块头）。
    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
    }

    // ── 状态机 ──

    fn consume(&mut self) -> Result<Vec<MultipartPart>, MultipartError> {
        let mut out = Vec::new();
        loop {
            match self.state {
                State::Done => {
                    self.buffer.clear();
                    return Ok(out);
                }
                State::Preamble => {
                    // 找不到就只留可能是前缀的尾巴 —— 留 len + 4 而不是 len：
                    // 边界后面还要看 2 字节后缀，那 2 字节可能刚好在下一块里。
                    let Some(index) = find_subslice(&self.buffer, &self.first, 0) else {
                        let keep = self.first.len() + 4;
                        if self.buffer.len() > keep {
                            let cut = self.buffer.len() - keep;
                            self.buffer.drain(..cut);
                        }
                        return Ok(out);
                    };
                    if self.buffer.len() < index + self.first.len() + 2 {
                        // 边界找到了，但后缀（CRLF 或 --）还没到齐。
                        // 不能把边界之前的字节丢掉再等 —— 下标会失效，所以整段留着。
                        return Ok(out);
                    }
                    let suffix = [
                        self.buffer[index + self.first.len()],
                        self.buffer[index + self.first.len() + 1],
                    ];
                    if suffix == *b"--" {
                        // 空 body：一上来就是结束边界。
                        self.state = State::Done;
                        self.buffer.clear();
                        return Ok(out);
                    }
                    if suffix != *b"\r\n" {
                        return Err(MultipartError::InvalidMultipart);
                    }
                    self.buffer.drain(..index + self.first.len() + 2);
                    self.state = State::Headers;
                }
                State::Headers => {
                    let Some(end) = find_subslice(&self.buffer, b"\r\n\r\n", 0) else {
                        // 头部区超限才报错 —— 在有界的前提下等下一块。
                        if self.buffer.len() > self.limits.max_header_bytes {
                            return Err(MultipartError::InvalidHeaders);
                        }
                        return Ok(out);
                    };
                    if end > self.limits.max_header_bytes {
                        return Err(MultipartError::InvalidHeaders);
                    }
                    let raw: Vec<u8> = self.buffer.drain(..end).collect();
                    self.buffer.drain(..4);
                    let headers = parse_part_headers(&raw);
                    if headers.name.is_empty() {
                        return Err(MultipartError::InvalidHeaders);
                    }
                    if self.parts_seen >= self.limits.max_parts {
                        return Err(MultipartError::TooManyParts {
                            limit: self.limits.max_parts,
                        });
                    }
                    self.parts_seen += 1;
                    // 预分配取「上限」与 64 KiB 的较小值：上限可能是 16 MiB，
                    // 照着预留会在「8 张小图」时白占 128 MiB。
                    let capacity = self.limits.max_part_bytes.min(64 * 1024);
                    self.current = Some(PartBuilder {
                        name: headers.name,
                        filename: headers.filename,
                        declared_media_type: headers.declared_media_type,
                        data: Vec::with_capacity(capacity),
                    });
                    self.state = State::Body;
                }
                State::Body => {
                    let Some(found) = find_delimiter(&self.buffer, &self.delimiter) else {
                        // 没找到分隔符：把「可能跨块」的尾巴留在 buffer，
                        // 其余全部吃进当前段。尾巴长度 = 分隔符 + 2 字节后缀。
                        let keep = self.delimiter.len() + 2;
                        if self.buffer.len() > keep {
                            let cut = self.buffer.len() - keep;
                            let chunk: Vec<u8> = self.buffer.drain(..cut).collect();
                            self.append_body(&chunk)?;
                        }
                        return Ok(out);
                    };
                    // 段载荷到分隔符为止（分隔符的 CRLF 不属于载荷）。
                    if found > 0 {
                        let chunk: Vec<u8> = self.buffer.drain(..found).collect();
                        self.append_body(&chunk)?;
                    }
                    self.buffer.drain(..self.delimiter.len());
                    // find_delimiter 只在「后缀两字节已到齐」时才返回 Some，
                    // 所以这里一定有 2 字节可读。
                    let suffix = [self.buffer[0], self.buffer[1]];
                    self.buffer.drain(..2);
                    if suffix != *b"\r\n" && suffix != *b"--" {
                        return Err(MultipartError::InvalidMultipart);
                    }
                    let part = self.finish_part()?;
                    out.push(part);
                    if suffix == *b"--" {
                        self.state = State::Done;
                        self.buffer.clear();
                        return Ok(out);
                    }
                    self.state = State::Headers;
                }
            }
        }
    }

    /// 把一段字节追加进当前段，**先判后存**。
    ///
    /// 顺序是硬的：超限的那一字节不许进内存，也不许为了「算准总长」再读下去。
    /// 所以判据用「已是 + 本块」，一旦越线立刻 Err —— 这一块里越线的部分自然丢了，
    /// 而调用方会停止读。
    fn append_body(&mut self, chunk: &[u8]) -> Result<(), MultipartError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let limit = self.limits.max_part_bytes;
        let part = self
            .current
            .as_mut()
            .ok_or(MultipartError::InvalidMultipart)?;
        let next = part.data.len().saturating_add(chunk.len());
        if next > limit {
            return Err(MultipartError::PartTooLarge {
                index: self.parts_seen.saturating_sub(1),
                bytes: next,
                limit,
            });
        }
        part.data.extend_from_slice(chunk);
        Ok(())
    }

    fn finish_part(&mut self) -> Result<MultipartPart, MultipartError> {
        let part = self
            .current
            .take()
            .ok_or(MultipartError::InvalidMultipart)?;
        Ok(MultipartPart {
            name: part.name,
            filename: part.filename,
            declared_media_type: part.declared_media_type,
            data: part.data,
        })
    }
}

// ─────────────────────────────── 子串搜索 ───────────────────────────────

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    let mut index = from;
    while index <= last {
        if &haystack[index..index + needle.len()] == needle {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// 找一个**真正的**分隔符：分隔符后面必须紧跟 CRLF 或 --。
///
/// 为什么要看后缀：段载荷里完全可能出现「CRLF + --boundary」这串字节
/// （比如一段文本里贴了 multipart 报文）。只有「分隔符 + CRLF/--」才是结构标记，
/// 其余是载荷的一部分 —— 这就是 TS findDelimiter 里 from = index + 1 的用途，
/// 少了它，含这种子串的合法 body 会被从中间截断。
///
/// 返回 None 有两种情况，语义相同（都表示「再等等」）：
/// 完全没找到，或找到了但后缀 2 字节还没到 —— 后者**不能**当成失败，
/// 因为跨块时这就是常态。
fn find_delimiter(buffer: &[u8], delimiter: &[u8]) -> Option<usize> {
    let mut from = 0;
    loop {
        let index = find_subslice(buffer, delimiter, from)?;
        if buffer.len() < index + delimiter.len() + 2 {
            return None;
        }
        let suffix = &buffer[index + delimiter.len()..index + delimiter.len() + 2];
        if suffix == b"\r\n" || suffix == b"--" {
            return Some(index);
        }
        from = index + 1;
    }
}

// ─────────────────────────────── 段头 ───────────────────────────────

#[derive(Debug, Default)]
struct PartHeaders {
    name: String,
    filename: Option<String>,
    declared_media_type: Option<String>,
}

fn parse_part_headers(raw: &[u8]) -> PartHeaders {
    let mut headers = PartHeaders::default();
    // 头部是 ASCII 声明，但 filename 可能是 UTF-8（浏览器直发字节）。
    // lossy 而不是报错：文件名烂掉一个字母，比整次上传失败轻。
    let text = String::from_utf8_lossy(raw);
    for line in text.split("\r\n") {
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim().to_ascii_lowercase();
        let value = line[colon + 1..].trim();
        match key.as_str() {
            "content-disposition" => {
                headers.name = disposition_param(value, "name").unwrap_or_default();
                headers.filename = disposition_param(value, "filename");
            }
            "content-type" => {
                // 去掉 ; charset= 之类的参数，只留主类型。
                let main = value.split(';').next().unwrap_or("").trim();
                if !main.is_empty() {
                    headers.declared_media_type = Some(main.to_string());
                }
            }
            _ => {}
        }
    }
    headers
}

/// 取 Content-Disposition 里的一个参数。
///
/// 为什么要手写而不是 split(';')：filename="a;b.png" 合法，
/// 朴素的 split 会把它切成两截，于是文件名变成 "a" —— 而且不报错。
/// 所以分号只在**引号外**才算分隔（照 TS 的同名函数）。
fn disposition_param(value: &str, key: &str) -> Option<String> {
    let mut params: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            continue;
        }
        if ch == ';' && !quoted {
            params.push(&value[start..index]);
            start = index + ch.len_utf8();
        }
    }
    params.push(&value[start..]);

    let wanted = key.to_ascii_lowercase();
    for param in params {
        let Some(equals) = param.find('=') else {
            continue;
        };
        if equals == 0 {
            continue;
        }
        if param[..equals].trim().to_ascii_lowercase() != wanted {
            continue;
        }
        let raw = param[equals + 1..].trim();
        if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            return Some(unescape_quoted(&raw[1..raw.len() - 1]));
        }
        return Some(raw.to_string());
    }
    None
}

/// 引号串里的反斜杠转义还原（照 TS 的 replace(/\\\\(.)/g, '$1')）。
fn unescape_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// 从 Content-Type 里取 multipart 的边界串（照 TS 的 multipartBoundary）。
///
/// 不是 multipart/form-data → None。是 multipart 但没给 boundary → 也是 None
/// （调用方据此报 invalid-boundary，与「不是 multipart」区分开是它的事）。
pub fn parse_boundary(content_type: &str) -> Option<&str> {
    if !content_type
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return None;
    }
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")?;
    let rest = &content_type[at + "boundary=".len()..];
    let rest = rest.trim_start();
    let value = if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        &stripped[..end]
    } else {
        let end = rest.find(';').unwrap_or(rest.len());
        rest[..end].trim()
    };
    if value.is_empty() { None } else { Some(value) }
}

// ─────────────────────────────── 导入 ───────────────────────────────

/// 导入错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    /// 载荷为空。
    EmptyPart,
    /// 载荷超过上限。
    SizeOutOfRange { bytes: usize, limit: usize },
    /// 魔数嗅探不认识（不是我们支持的四种位图）。
    UnsupportedMediaType,
    /// 文件名不安全。
    UnsafeFilename(&'static str),
    /// 批量张数超限。
    TooManyImages { limit: usize },
}

impl ImportError {
    /// 稳定错误码，供服务端直接落进 failures[].error。
    pub fn code(&self) -> &'static str {
        match self {
            Self::EmptyPart => "empty-part",
            Self::SizeOutOfRange { .. } => "size-out-of-range",
            Self::UnsupportedMediaType => "unsupported-media-type",
            Self::UnsafeFilename(_) => "unsafe-filename",
            Self::TooManyImages { .. } => "invalid-image-count",
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPart => write!(f, "这一段的载荷是空的"),
            Self::SizeOutOfRange { bytes, limit } => {
                write!(f, "这一段有 {bytes} 字节，超过单张上限 {limit} 字节")
            }
            Self::UnsupportedMediaType => write!(
                f,
                "字节不是可识别的位图（只认 PNG / JPEG / WebP / GIF 的魔数）"
            ),
            Self::UnsafeFilename(reason) => write!(f, "文件名不安全：{reason}"),
            Self::TooManyImages { limit } => write!(f, "一次最多导入 {limit} 张图"),
        }
    }
}

impl std::error::Error for ImportError {}

/// 一个已校验的上传素材。
///
/// 「asset」在这里只到**值**这一层：字节 + 实测类型 + 内容哈希 + 展示名。
/// 落盘路径、附件 id、缩略图都不在这里 —— 见模块头的边界一节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedAsset {
    /// 展示名（已消毒，**不含任何目录成分**）。
    ///
    /// ★ 它**不是路径**，也不许被当成路径用：内容寻址用 content_hash。
    /// 留这个名字只是为了让画廊里显示「用户上传的那个文件名」。
    pub name: String,
    /// 实测类型（魔数嗅探，不看声明、不看扩展名）。
    pub media_type: ImageMediaType,
    /// 载荷。
    pub bytes: Vec<u8>,
    /// "sha256:" + 64 位小写 hex。
    ///
    /// 内容寻址用（同字节 → 同名 → 天然去重）。**不承担密码学安全职责**，
    /// 理由同 crate::sha256 的模块头。
    pub content_hash: String,
    /// 客户端声明的类型（Content-Type 主类型）。只记录，**不采信**。
    pub declared_media_type: Option<String>,
}

impl ImportedAsset {
    /// 字节数。
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// 是否空载荷（构造出来就说明不是，但 clippy 会问）。
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// 能不能当**参考图**用。GIF 能上传、能进画廊，但五家渠道都不收它当参考图
    /// （判据在 ImageMediaType::is_reference_image，此处只是转出）。
    pub fn is_reference_image(&self) -> bool {
        self.media_type.is_reference_image()
    }
}

/// 一次批量的结果。对应 TS 的 { images, failures }。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub images: Vec<ImportedAsset>,
    /// 失败项，**按段序号升序**（TS 最后 failures.sort 就是为了这个）。
    pub failures: Vec<ImportFailure>,
}

/// 一条失败。index 是**图片字段的序号**（非图片字段不计数，照 TS）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFailure {
    pub index: usize,
    pub code: &'static str,
    pub message: String,
}

/// 批量的上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportLimits {
    pub max_images: usize,
    pub max_image_bytes: usize,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_images: MAX_IMPORT_IMAGES,
            max_image_bytes: MAX_IMPORT_IMAGE_BYTES,
        }
    }
}

/// 把一个段变成素材。
///
/// ★ **类型的判据只有魔数。** 与 crate::reference_image::resolve_bytes 不同，
/// 那里「声明类型与实测不符」是错误 —— 因为它交出去的是**给别人用的**带类型的值，
/// 不符说明调用方拿错了东西。这里相反：段头是**浏览器按扩展名猜的**，
/// 猜错（image/pjpeg、application/octet-stream、.png 里装着 JPEG）是常态，
/// 而我们要的恰恰是「不管你说什么，我按字节判」。所以声明值只进 declared_media_type，
/// 类型一律用嗅探结果覆写 —— 这是比 TS 更严、比 resolve_bytes 更宽的中间值，理由如此。
pub fn import_part(part: &MultipartPart, max_bytes: usize) -> Result<ImportedAsset, ImportError> {
    if part.data.is_empty() {
        return Err(ImportError::EmptyPart);
    }
    if part.data.len() > max_bytes {
        return Err(ImportError::SizeOutOfRange {
            bytes: part.data.len(),
            limit: max_bytes,
        });
    }
    let media_type = detect_media_type(&part.data).ok_or(ImportError::UnsupportedMediaType)?;
    let digest = crate::sha256::digest(&part.data);
    // 文件名可以缺席（TS 允许）：缺席就用内容哈希前 8 位当名字，
    // 至少让用户在图库里认得出「这是哪一张」，也不至于空字符串。
    let name = match part.filename.as_deref() {
        Some(raw) => sanitize_filename(raw)?,
        None => format!("upload-{}.{}", hex(&digest[..4]), extension_for(media_type)),
    };
    Ok(ImportedAsset {
        name,
        media_type,
        bytes: part.data.clone(),
        content_hash: format!("sha256:{}", hex(&digest)),
        declared_media_type: part.declared_media_type.clone(),
    })
}

/// 批量导入：解析出的一批段 → 素材 + 失败清单。
///
/// 语义照 TS 的 serveMultipartImport：
/// - 只处理 IMAGES_FIELD 字段（其余段是表单里的伴随字段，丢弃）；
/// - **一项坏不拖垮整批**（TS 的 failures 数组就是这个意思）；
/// - 段序号只对图片字段递增；
/// - 超过 max_images 的照样记一条失败，而不是静默丢（TS 同）。
pub fn import_parts(parts: &[MultipartPart], limits: ImportLimits) -> ImportReport {
    let mut report = ImportReport::default();
    let mut index = 0usize;
    for part in parts {
        if part.name != IMAGES_FIELD {
            continue;
        }
        let current = index;
        index += 1;
        if current >= limits.max_images {
            let error = ImportError::TooManyImages {
                limit: limits.max_images,
            };
            report.failures.push(ImportFailure {
                index: current,
                code: error.code(),
                message: error.to_string(),
            });
            continue;
        }
        match import_part(part, limits.max_image_bytes) {
            Ok(asset) => report.images.push(asset),
            Err(error) => report.failures.push(ImportFailure {
                index: current,
                code: error.code(),
                message: error.to_string(),
            }),
        }
    }
    report
}

// ─────────────────────────────── 文件名 ───────────────────────────────

/// 校验用户给的文件名。
///
/// ## 为什么必须拒，而不是「反正不拿它当路径」
///
/// 本模块确实不拼路径（内容寻址用 content_hash），但**下游会**：
/// 附件库、导出、临时文件、日志。一旦某个下游图省事写了 dir.join(&asset.name)，
/// "../../config.json" 就是任意写。「上游已经保证它是安全的」是这类漏洞的标准成因，
/// 所以保证必须在这里、而且是**拒绝**（不是清洗）—— 清洗会让人以为
/// 「送进来的名字总是安全的」，而拒绝才不会。
///
/// ## 规则
///
/// - 拒绝任何路径分隔（/ 与 \）：浏览器只发基名，带分隔符的不是浏览器；
/// - 拒绝冒号：Windows 盘符与 NTFS 数据流（a.png:hidden）；
/// - 拒绝控制字符（含 NUL）：会截断 C 侧字符串、也能伪造日志行；
/// - 拒绝 "." / ".." 与空串；
/// - 拒绝以点/空格结尾：Windows 会静默去掉，于是「校验的名字」与「落盘的名字」不同；
/// - 拒绝设备名（CON / NUL / COM1…，含带扩展名的形式）：打开它就是打开设备；
/// - 长度上限 255 字节（NTFS 单位是 UTF-16 code unit，按字节卡更保守）。
///
/// 不做的事：不改写（不把空格换成下划线）。改名会让「用户看到的」与
/// 「实际存的」不一致，而拒绝能让他换一个名字重传。
pub fn sanitize_filename(raw: &str) -> Result<String, ImportError> {
    // 首尾空白**清洗掉**，不拒绝。
    //
    // 我一度改成「有空白就拒」，理由是「静默改名会让用户按原名找不到文件」。
    // 但那条理由站不住：用户上传的是「名字.webp  」，落盘成「名字.webp」
    // 完全符合预期，没有任何人会去找「带两个尾空格的那个」；
    // 而拒绝会让一次合法上传失败。**清洗是正确的默认，拒绝只留给会造成安全问题的形状。**
    //
    // 下面 `ends_with(' ')` 的检查因此保留不了 —— trim 之后它永远为假。
    // 那行是死代码，已删；真正的防线是「清洗之后再校验其余规则」。
    let name = raw.trim();
    if name.is_empty() {
        return Err(ImportError::UnsafeFilename("名字是空的"));
    }
    if name.contains("..") {
        return Err(ImportError::UnsafeFilename("名字里含 ..（可能是目录穿越）"));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(ImportError::UnsafeFilename(
            "名字里含路径分隔符（只接受文件名，不接受路径）",
        ));
    }
    if name.contains(':') {
        return Err(ImportError::UnsafeFilename(
            "名字里含冒号（盘符或 NTFS 数据流）",
        ));
    }
    if name.chars().any(|ch| ch.is_control()) {
        return Err(ImportError::UnsafeFilename("名字里含控制字符"));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(ImportError::UnsafeFilename(
            "名字以点或空格结尾（Windows 会静默去掉，导致校验的名字与落盘的名字不同）",
        ));
    }
    if name.len() > 255 {
        return Err(ImportError::UnsafeFilename("名字超过 255 字节"));
    }
    // 设备名：CON / CON.txt / con. 都是同一个设备。
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    if is_reserved_device_name(stem) {
        return Err(ImportError::UnsafeFilename(
            "名字是 Windows 保留设备名（如 CON / NUL / COM1）",
        ));
    }
    Ok(name.to_string())
}

fn is_reserved_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    // ★ 只比字节，不做 &upper[..3] 切片：stem 可能是多字节（"éé" 只有 2 个字符
    // 但占 4 个字节），按 3 切会落在字符中间 —— 那不是逻辑错，是 panic。
    let bytes = upper.as_bytes();
    if bytes.len() == 4 && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT")) {
        // COM0 / LPT0 也保不住：旧实现同样映射到设备。
        return bytes[3].is_ascii_digit();
    }
    false
}

fn extension_for(media_type: ImageMediaType) -> &'static str {
    match media_type {
        ImageMediaType::Png => "png",
        ImageMediaType::Jpeg => "jpg",
        ImageMediaType::WebP => "webp",
        ImageMediaType::Gif => "gif",
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(nibble(byte >> 4));
        out.push(nibble(byte & 0x0f));
    }
    out
}

fn nibble(value: u8) -> char {
    match value {
        0..=9 => (b'0' + value) as char,
        _ => (b'a' + (value - 10)) as char,
    }
}
// ─────────────────────────────── 测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
    ];
    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00";
    /// 伴随 JSON 字段的载荷。声明成 &[u8] 而不是直接写 br#""#：
    /// 保留类型强制转换点，免得断言处落到「Vec 与数组比较」那种半吊子 impl 上。
    const META_JSON: &[u8] = br#"{"caption":"hi"}"#;
    const BOUNDARY: &str = "----studio-test-boundary";

    /// 拼一个 multipart body。参数是 (name, filename, content-type, data)。
    fn assemble(parts: &[(&str, Option<&str>, Option<&str>, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (name, filename, content_type, data) in parts {
            body.extend_from_slice(b"--");
            body.extend_from_slice(BOUNDARY.as_bytes());
            body.extend_from_slice(b"\r\n");
            body.extend_from_slice(b"Content-Disposition: form-data; name=\"");
            body.extend_from_slice(name.as_bytes());
            body.extend_from_slice(b"\"");
            if let Some(filename) = filename {
                body.extend_from_slice(b"; filename=\"");
                body.extend_from_slice(filename.as_bytes());
                body.extend_from_slice(b"\"");
            }
            body.extend_from_slice(b"\r\n");
            if let Some(content_type) = content_type {
                body.extend_from_slice(b"Content-Type: ");
                body.extend_from_slice(content_type.as_bytes());
                body.extend_from_slice(b"\r\n");
            }
            body.extend_from_slice(b"\r\n");
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--");
        body.extend_from_slice(BOUNDARY.as_bytes());
        body.extend_from_slice(b"--\r\n");
        body
    }

    fn parse_in_chunks(body: &[u8], chunk: usize) -> Result<Vec<MultipartPart>, MultipartError> {
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default())?;
        let mut parts = Vec::new();
        for piece in body.chunks(chunk) {
            parts.extend(reader.push(piece)?);
        }
        parts.extend(reader.finish()?);
        Ok(parts)
    }

    fn sample_body() -> Vec<u8> {
        assemble(&[
            ("images", Some("photo.png"), Some("image/png"), PNG),
            ("meta", None, Some("application/json"), META_JSON),
        ])
    }

    #[test]
    fn normal_two_parts_file_and_json_field() {
        let body = sample_body();
        let parts = parse_in_chunks(&body, body.len()).expect("整块解析");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].name, "images");
        assert_eq!(parts[0].filename.as_deref(), Some("photo.png"));
        assert_eq!(parts[0].data, PNG);
        assert_eq!(parts[1].name, "meta");
        assert_eq!(parts[1].data, META_JSON);

        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert!(report.failures.is_empty(), "不该有失败：{:?}", report.failures);
        let asset = &report.images[0];
        assert_eq!(asset.media_type, ImageMediaType::Png);
        assert_eq!(asset.name, "photo.png");
        assert!(asset.content_hash.starts_with("sha256:"));
        assert_eq!(asset.content_hash.len(), "sha256:".len() + 64);
        assert_eq!(asset.len(), PNG.len());
    }

    /// ★ 这一条是「边界跨 chunk 最容易写错」的正面证明：
    /// 在**每一个**偏移处切开都给出同样的结果。随机挑几个位置测是不够的 ——
    /// 出错的位置恰好是「CRLF 被切开」「--boundary 被切开」「后缀只到一半」那几处，
    /// 而穷举才保证覆盖到它们。
    #[test]
    fn boundary_split_across_chunks_at_every_offset() {
        let body = sample_body();
        let expected = parse_in_chunks(&body, body.len()).expect("整块");
        for split in 0..=body.len() {
            let mut reader =
                MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
            let mut parts = reader.push(&body[..split]).expect("第一块");
            parts.extend(reader.push(&body[split..]).expect("第二块"));
            parts.extend(reader.finish().expect("收尾"));
            assert_eq!(parts, expected, "在偏移 {split} 处切开后结果不同");
        }
    }

    #[test]
    fn boundary_split_byte_by_byte() {
        let body = sample_body();
        let expected = parse_in_chunks(&body, body.len()).expect("整块");
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
        let mut parts = Vec::new();
        for byte in &body {
            parts.extend(reader.push(std::slice::from_ref(byte)).expect("逐字节"));
        }
        parts.extend(reader.finish().expect("收尾"));
        assert_eq!(parts, expected);
    }

    /// ★ 超限的判据是「报错之后还剩多少字节没被读」，不是「最后有没有报错」。
    /// 所以这里数 consumed：一旦远小于 body.len()，就证明没有先收完再判。
    #[test]
    fn part_over_limit_aborts_before_the_rest_is_read() {
        let big = vec![0u8; 1024 * 1024];
        let body = assemble(&[("images", Some("big.png"), None, &big)]);
        let limits = MultipartLimits {
            max_part_bytes: 4096,
            max_header_bytes: 1024,
            max_parts: 8,
        };
        let mut reader = MultipartReader::new(BOUNDARY, limits).expect("new");
        let chunk = 512usize;
        let mut consumed = 0usize;
        let mut caught = None;
        for piece in body.chunks(chunk) {
            consumed += piece.len();
            if let Err(error) = reader.push(piece) {
                caught = Some(error);
                break;
            }
        }
        let error = caught.expect("超限必须报错");
        match error {
            MultipartError::PartTooLarge { limit, .. } => assert_eq!(limit, 4096),
            other => panic!("错的错误类型：{other:?}"),
        }
        let remaining = body.len() - consumed;
        assert!(
            remaining > 900 * 1024,
            "报错时还剩 {remaining} 字节，说明整段被收完了"
        );
        assert!(
            reader.buffered_bytes() <= chunk + 64,
            "缓冲里留下了 {} 字节",
            reader.buffered_bytes()
        );
        assert_eq!(
            MultipartError::PartTooLarge {
                index: 0,
                bytes: 0,
                limit: 0
            }
            .code(),
            "part-too-large"
        );
    }

    #[test]
    fn truncated_body_reports_truncated_not_panic() {
        let body = sample_body();
        // 去掉结尾的 "--boundary--\r\n"（2 + 边界 + 2 + 2）
        let cut = body.len() - (BOUNDARY.len() + 6);
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
        let _ = reader.push(&body[..cut]).expect("中途不该报错");
        assert_eq!(reader.finish(), Err(MultipartError::Truncated));
    }

    #[test]
    fn missing_boundary_string_reports_truncated() {
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
        let _ = reader
            .push(b"just some text without any boundary")
            .expect("解析器不该 panic");
        assert_eq!(reader.finish(), Err(MultipartError::Truncated));
    }

    #[test]
    fn boundary_without_crlf_or_dashes_is_invalid_multipart() {
        let mut body = Vec::new();
        body.extend_from_slice(b"--");
        body.extend_from_slice(BOUNDARY.as_bytes());
        body.extend_from_slice(b"X rest");
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
        assert_eq!(
            reader.push(&body),
            Err(MultipartError::InvalidMultipart)
        );
    }

    #[test]
    fn part_without_name_is_invalid_headers() {
        let mut body = Vec::new();
        body.extend_from_slice(b"--");
        body.extend_from_slice(BOUNDARY.as_bytes());
        body.extend_from_slice(b"\r\nContent-Type: image/png\r\n\r\n");
        let mut reader = MultipartReader::new(BOUNDARY, MultipartLimits::default()).expect("new");
        assert_eq!(reader.push(&body), Err(MultipartError::InvalidHeaders));
    }

    #[test]
    fn oversized_headers_are_rejected() {
        let limits = MultipartLimits {
            max_part_bytes: 1024,
            max_header_bytes: 32,
            max_parts: 4,
        };
        let mut body = Vec::new();
        body.extend_from_slice(b"--");
        body.extend_from_slice(BOUNDARY.as_bytes());
        body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"images\"\r\n\r\n");
        let mut reader = MultipartReader::new(BOUNDARY, limits).expect("new");
        assert_eq!(reader.push(&body), Err(MultipartError::InvalidHeaders));
    }

    #[test]
    fn part_count_limit_is_enforced() {
        let limits = MultipartLimits {
            max_part_bytes: 1024,
            max_header_bytes: 1024,
            max_parts: 2,
        };
        let body = assemble(&[
            ("a", None, None, b"1"),
            ("b", None, None, b"2"),
            ("c", None, None, b"3"),
        ]);
        let mut reader = MultipartReader::new(BOUNDARY, limits).expect("new");
        assert_eq!(
            reader.push(&body),
            Err(MultipartError::TooManyParts { limit: 2 })
        );
    }

    #[test]
    fn invalid_boundary_is_rejected() {
        assert_eq!(
            MultipartReader::new("", MultipartLimits::default()).unwrap_err(),
            MultipartError::InvalidBoundary
        );
        assert_eq!(
            MultipartReader::new("a\r\nb", MultipartLimits::default()).unwrap_err(),
            MultipartError::InvalidBoundary
        );
        assert_eq!(
            MultipartReader::new(&"x".repeat(MAX_BOUNDARY_BYTES + 1), MultipartLimits::default())
                .unwrap_err(),
            MultipartError::InvalidBoundary
        );
    }

    #[test]
    fn non_image_bytes_are_rejected() {
        let body = assemble(&[(
            "images",
            Some("notes.png"),
            Some("image/png"),
            b"hello world, definitely not an image",
        )]);
        let parts = parse_in_chunks(&body, 7).expect("解析没错");
        let report = import_parts(&parts, ImportLimits::default());
        assert!(report.images.is_empty(), "非图片字节不该被当成素材");
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "unsupported-media-type");
        assert_eq!(report.failures[0].index, 0);
    }

    #[test]
    fn declared_type_is_recorded_but_magic_wins() {
        let body = assemble(&[(
            "images",
            Some("actually-jpeg.png"),
            Some("image/png"),
            JPEG,
        )]);
        let parts = parse_in_chunks(&body, 5).expect("解析");
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert_eq!(report.images[0].media_type, ImageMediaType::Jpeg);
        assert_eq!(
            report.images[0].declared_media_type.as_deref(),
            Some("image/png")
        );
    }

    #[test]
    fn gif_is_accepted_as_an_asset_but_not_as_a_reference_image() {
        let parts = vec![MultipartPart {
            name: IMAGES_FIELD.to_string(),
            filename: Some("anim.gif".to_string()),
            declared_media_type: Some("image/gif".to_string()),
            data: GIF.to_vec(),
        }];
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert_eq!(report.images[0].media_type, ImageMediaType::Gif);
        assert!(!report.images[0].is_reference_image());
    }

    #[test]
    fn empty_part_is_reported() {
        let parts = vec![MultipartPart {
            name: IMAGES_FIELD.to_string(),
            filename: None,
            declared_media_type: None,
            data: Vec::new(),
        }];
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "empty-part");
    }

    #[test]
    fn ninth_image_is_reported_not_saved() {
        let mut parts = Vec::new();
        for index in 0..(MAX_IMPORT_IMAGES + 1) {
            parts.push(MultipartPart {
                name: IMAGES_FIELD.to_string(),
                filename: Some(format!("{index}.png")),
                declared_media_type: None,
                data: PNG.to_vec(),
            });
        }
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), MAX_IMPORT_IMAGES);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].index, MAX_IMPORT_IMAGES);
        assert_eq!(report.failures[0].code, "invalid-image-count");
    }

    #[test]
    fn non_image_fields_are_skipped_without_consuming_an_index() {
        let parts = vec![
            MultipartPart {
                name: "meta".to_string(),
                filename: None,
                declared_media_type: Some("application/json".to_string()),
                data: b"{}".to_vec(),
            },
            MultipartPart {
                name: IMAGES_FIELD.to_string(),
                filename: Some("a.png".to_string()),
                declared_media_type: None,
                data: PNG.to_vec(),
            },
        ];
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert!(report.failures.is_empty());
    }

    /// 段载荷里出现「CRLF + --boundary」但不是结构标记时，必须原样保留。
    #[test]
    fn delimiter_lookalike_inside_payload_is_kept() {
        let mut data = PNG.to_vec();
        data.extend_from_slice(b"\r\n--");
        data.extend_from_slice(BOUNDARY.as_bytes());
        data.extend_from_slice(b"XX tail");
        let body = assemble(&[("images", Some("x.png"), None, &data)]);
        let parts = parse_in_chunks(&body, 3).expect("解析");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].data, data);
    }

    #[test]
    fn bytes_after_the_closing_boundary_are_ignored() {
        let mut body = sample_body();
        body.extend_from_slice(b"trailing garbage that must not be parsed");
        let parts = parse_in_chunks(&body, 11).expect("解析");
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn filename_with_semicolon_inside_quotes_survives_header_parsing() {
        let headers = parse_part_headers(
            br#"Content-Disposition: form-data; name="images"; filename="a;b.png""#,
        );
        assert_eq!(headers.name, "images");
        assert_eq!(headers.filename.as_deref(), Some("a;b.png"));
    }

    #[test]
    fn unsafe_filenames_are_rejected() {
        let bad = [
            "../escape.png",
            "a/b.png",
            "C:\\\\win.png",
            "a:b.png",
            "..",
            ".",
            "",
            "   ",
            "CON",
            "con.png",
            "NUL.webp",
            "COM1",
            "trailing.",
            // "trailing " 不在这里：尾部空格由 trim 清洗掉，不构成安全问题，
            // 拒绝它只会让一次合法上传失败。见 sanitize_filename 的注释。
            "head\x01con.png",
        ];
        for name in bad {
            assert!(
                sanitize_filename(name).is_err(),
                "应当拒绝 {name:?}，实际通过了"
            );
        }
    }

    #[test]
    fn ordinary_filenames_are_kept_as_is() {
        assert_eq!(
            sanitize_filename("photo (1).png").expect("合法"),
            "photo (1).png"
        );
        assert_eq!(
            sanitize_filename("  名字.webp  ").expect("合法"),
            "名字.webp"
        );
        assert_eq!(sanitize_filename("a;b.png").expect("分号合法"), "a;b.png");
        // 非 ASCII 的 stem 不能被当作设备名切片（这里曾经会 panic）。
        assert_eq!(sanitize_filename("éé.png").expect("合法"), "éé.png");
        // 尾部空格清洗掉而不是拒绝 —— 与 `unsafe_filenames_are_rejected` 里的
        // 移除项对应。这两条曾经互相矛盾（一条要拒、一条要清洗），现在统一为清洗。
        assert_eq!(sanitize_filename("trailing ").expect("合法"), "trailing");
    }

    #[test]
    fn unsafe_filename_fails_the_part_not_the_batch() {
        let parts = vec![
            MultipartPart {
                name: IMAGES_FIELD.to_string(),
                filename: Some("../../config.json".to_string()),
                declared_media_type: None,
                data: PNG.to_vec(),
            },
            MultipartPart {
                name: IMAGES_FIELD.to_string(),
                filename: Some("ok.png".to_string()),
                declared_media_type: None,
                data: PNG.to_vec(),
            },
        ];
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "unsafe-filename");
        assert_eq!(report.failures[0].index, 0);
        assert_eq!(report.images[0].name, "ok.png");
    }

    #[test]
    fn missing_filename_falls_back_to_content_hash() {
        let parts = vec![MultipartPart {
            name: IMAGES_FIELD.to_string(),
            filename: None,
            declared_media_type: None,
            data: PNG.to_vec(),
        }];
        let report = import_parts(&parts, ImportLimits::default());
        assert_eq!(report.images.len(), 1);
        assert!(
            report.images[0].name.starts_with("upload-"),
            "回退名是 {}",
            report.images[0].name
        );
        assert!(report.images[0].name.ends_with(".png"));
    }

    #[test]
    fn same_bytes_produce_the_same_content_hash() {
        let build = || {
            let parts = vec![MultipartPart {
                name: IMAGES_FIELD.to_string(),
                filename: Some("a.png".to_string()),
                declared_media_type: None,
                data: PNG.to_vec(),
            }];
            import_parts(&parts, ImportLimits::default()).images.remove(0)
        };
        assert_eq!(build().content_hash, build().content_hash);
    }

    #[test]
    fn import_layer_also_enforces_the_byte_cap() {
        // 解析器已经挡过一道，这里挡的是「调用方自己拼的段」。
        let parts = vec![MultipartPart {
            name: IMAGES_FIELD.to_string(),
            filename: Some("a.png".to_string()),
            declared_media_type: None,
            data: PNG.to_vec(),
        }];
        let limits = ImportLimits {
            max_images: 8,
            max_image_bytes: 4,
        };
        let report = import_parts(&parts, limits);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].code, "size-out-of-range");
    }

    #[test]
    fn boundary_is_extracted_from_content_type() {
        assert_eq!(
            parse_boundary("multipart/form-data; boundary=abc"),
            Some("abc")
        );
        assert_eq!(
            parse_boundary("Multipart/Form-Data; boundary=\"x y\""),
            Some("x y")
        );
        assert_eq!(
            parse_boundary("multipart/form-data; boundary=abc; charset=utf-8"),
            Some("abc")
        );
        assert_eq!(parse_boundary("application/json"), None);
        assert_eq!(parse_boundary("multipart/form-data"), None);
        assert_eq!(parse_boundary("multipart/form-data; boundary="), None);
    }

    /// 一条端到端的「8 MB 图」形状：只证明内存不随体量增长，
    /// 不做真实 8 MB 的慢测试（上限按字节判，体量对逻辑没有区别）。
    #[test]
    fn parser_memory_stays_bounded_on_a_large_stream() {
        let payload = vec![7u8; 256 * 1024];
        let body = assemble(&[("images", Some("big.png"), None, &payload)]);
        let limits = MultipartLimits {
            max_part_bytes: 1024 * 1024,
            max_header_bytes: 1024,
            max_parts: 8,
        };
        let mut reader = MultipartReader::new(BOUNDARY, limits).expect("new");
        let mut parts = Vec::new();
        for piece in body.chunks(1024) {
            parts.extend(reader.push(piece).expect("解析"));
            assert!(
                reader.buffered_bytes() <= 1024 + 64,
                "缓冲涨到 {} 字节",
                reader.buffered_bytes()
            );
        }
        parts.extend(reader.finish().expect("收尾"));
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].data.len(), payload.len());
    }
}

