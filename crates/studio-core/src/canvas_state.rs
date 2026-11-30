//! 无限画布：会话级的画布内存镜像（照 canvas-state.ts / canvas-state-route.ts / canvas-tools.ts 转写）。
//!
//! ## 这里是什么
//!
//! 浏览器里那块 tldraw 无限画布由前端持有；对话 agent 在宿主进程里，看不见它。
//! 所以画布要把自己「说」给宿主听：每次形状/选区变化就推一份**紧凑快照**，
//! 宿主这边留一面**镜子**。系统提示里的那段画布摘要、`canvas_state` 工具、
//! `view_canvas` 看选区、`edit_image source=canvas_selection` 取参考图 —— 全读这面镜子。
//!
//! ## 三条边界（谁不做什么）
//!
//! - **不画 UI。** 画布是桌面端/前端的活；这里只收状态、只出摘要。
//!   本模块连渲染相关的类型都不引，让「这里出不了像素」是编译期事实。
//! - **不存盘。** 刻意的：画布是**临时工作区**。若持久化，「新会话」就会悄悄变成
//!   「恢复上次的画布」—— 但用户开新会话的意思是重来。TS 原注释也这么写
//!   （canvas-state.ts:8-10「Nothing here is persisted」）。所以进程退出即丢是**语义**，不是缺陷。
//! - **不做权限。** 会话隔离靠调用方按 `session_id` 分桶（`CanvasStateStore` 只认这个键，
//!   不校验它从哪来）。把「谁能写哪个会话」放进这里，就得知道令牌/身份，
//!   而这一层不该认识这些东西。
//!
//! 同理也**不做 HTTP**：方法、content-type、origin 同源、请求体大小是 HTTP 入口的活
//! （canvas-state-route.ts:39-51）。这个 crate 没有 HTTP 入口，硬搬进来会变成
//! 「有个函数没人调用，却看起来像已经验过了」。这里只做**请求体 JSON 的逐字段校验**。
//!
//! ## ★ 与 TS 的一处实质差异（未确认，必须写下来）
//!
//! 任务要求「节点有位置、尺寸、z 序」，但 **TS 侧推上来的节点里根本没有坐标**：
//! `CanvasNodeSummary`（shared.ts:124-148）只有 kind / galleryId / attachmentId /
//! attachment / name / width / height / text / prompt / provider / model。
//! tldraw 形状当然有 x/y/rotation/z，但 `describeShape()`（client/tl/canvas-sync.ts:69-111）
//! **刻意只摘摘要**，坐标一条都没进载荷 —— 因为模型要的是「画布上有什么」，不是几万个点。
//!
//! 所以本模块把 `x` / `y` / `@z` 做成**可选字段**（原生端的扩展）：
//! - 照 TS 原样推（不带坐标）→ 仍然合法，与旧客户端兼容；
//! - 带了坐标 → 逐字段验（有限、范围、z 整数且在范围内），错误要指名字段。
//!
//! 这条标「未确认」：原生客户端到底推不推坐标，得看桌面端的实现，我这里不能替它决定。
//!
//! ## 线程
//!
//! 结构体里**没有锁**。调用方把它放进自己的 `Mutex`/`RwLock` 里即可；
//! 把锁埋进来会让「一次请求里连续读摘要 + 读截图」变成两次加锁，中间还可能被换掉。

use std::collections::BTreeMap;
use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Serialize;
use serde_json::{Map, Value};

// ─────────────────────────────── 上限（照 TS 常量） ───────────────────────────────

/// 允许的节点类型，顺序照 shared.ts:97 原样抄（错误文案里按这个顺序列给调用方看）。
pub const CANVAS_NODE_KINDS: &[&str] = &[
    "image", "draw", "text", "note", "geo", "arrow", "frame", "other",
];

/// 接口 id（clientInstance）长度上限：shared.ts 那边是 MAX_CLIENT_INSTANCE_CHARS = 64。
pub const MAX_CLIENT_INSTANCE_CHARS: usize = 64;
/// 单条节点文本预览上限（canvas-state-route.ts:28 MAX_NODE_TEXT_CHARS = 200）。
pub const MAX_NODE_TEXT_CHARS: usize = 200;
/// 各种 id / 名字的长度上限（MAX_ID_CHARS = 256）。
pub const MAX_ID_CHARS: usize = 256;
/// provider id 上限：最长的是 "openai-compat"，32 足够（MAX_PROVIDER_CHARS）。
pub const MAX_PROVIDER_CHARS: usize = 32;
/// 模型 / ComfyUI 工作流标签上限（MAX_MODEL_CHARS = 128）。
pub const MAX_MODEL_CHARS: usize = 128;
/// 落地图带上来的生成提示词上限：**这是摘要视图**，画廊那边存全文（CANVAS_MAX_PROMPT_CHARS = 120）。
pub const MAX_PROMPT_CHARS: usize = 120;

/// 一次推送里最多列多少个节点（CANVAS_MAX_NODES = 48）。
///
/// ★ 为什么是 48 而不是 100000：`nodeCount` 是「画布上一共多少个形状」，
///   `nodes` 只是**给模型看的前缀**。前端裁到 48 再传，摘要才不会把上下文吃光。
pub const MAX_NODES: usize = 48;
/// 选区身份列表上限（CANVAS_MAX_SELECTION_ITEMS = 16）。
pub const MAX_SELECTION_ITEMS: usize = 16;
/// 选区类型列表上限（CANVAS_MAX_SELECTION_KINDS = 8，正好等于类型总数）。
pub const MAX_SELECTION_KINDS: usize = 8;
/// 选区个数上限（canvas-state-route.ts:35 MAX_SELECTION_COUNT = 1_000）。
pub const MAX_SELECTION_COUNT: u64 = 1_000;
/// `nodeCount` 上限（canvas-state-route.ts:34 MAX_NODE_COUNT = 100_000）。
pub const MAX_NODE_COUNT: u64 = 100_000;

/// 单个尺寸上限（canvas-state-route.ts:227 的 `> 1_000_000` 拒绝）。
///
/// ★ 注意 TS 放行 **0**（只拒负），所以这里也是 0..=1_000_000。
///   任务书写的是「尺寸正」，但源码口径是「非负」—— 按源码，并在此标注差异。
pub const MAX_DIMENSION: f64 = 1_000_000.0;

/// 坐标绝对值上限（**原生扩展，TS 无此字段**）。
///
/// 为什么不设成「有限就行」：tldraw 的无限画布理论上能拖到很远，但 1e7 个画布单位
/// 已经远远超出任何真实视口。放开到 f64 全域，等于把「1e300」这种明显是 bug 或攻击的
/// 值当成正常坐标收下，最后在摘要/下游几何计算里炸成 NaN。
pub const MAX_ABS_COORD: f64 = 10_000_000.0;

/// z 序绝对值上限（**原生扩展，TS 无此字段**）。
///
/// 取整数：图层序是有序离散值，小数 z 只会让「谁在上面」变成浮点比较的运气问题。
pub const MAX_ABS_Z: i64 = 1_000_000;

/// `updatedAt` 与宿主当前时间允许的偏差（canvas-state-route.ts:94 的 5 分钟）。
///
/// ★ 为什么要拒未来/过去太远的时间戳：这个值只用来算摘要里的「updated N ago」。
///   客户端时钟坏掉（时区错、设备时间乱）时，摘要会显示「updated -3600min ago」
///   或者「updated 99999min ago」—— 那比不显示更误导，所以边界上直接拒。
pub const UPDATED_AT_SKEW_MS: i64 = 5 * 60_000;

/// 断线墓碑保留时长（canvas-state.ts:127 的 5 分钟）。
///
/// ★ 为什么断线了还要留墓碑：页面卸载时那份「connected:false」是 best-effort 发出的，
///   而它**之前**的几次推送可能还在路上。没有墓碑，一个旧上传能把已关闭的画布
///   「复活」，或者用旧选区覆盖新选区。
pub const SEQUENCE_TOMBSTONE_MS: i64 = 5 * 60_000;

/// 摘要里最多逐条列几个节点（canvas-state.ts:55 DIGEST_NODE_LIMIT = 24）。
pub const DIGEST_NODE_LIMIT: usize = 24;
/// 摘要里最多逐条列几个选中形状（canvas-state.ts:57 DIGEST_SELECTION_LIMIT = 12）。
pub const DIGEST_SELECTION_LIMIT: usize = 12;
/// `selectionRevision` 长度上限（canvas-state-route.ts:136）。
pub const MAX_SELECTION_REVISION_CHARS: usize = 64;
/// `selectionError` 长度上限（canvas-state-route.ts:137）。
pub const MAX_SELECTION_ERROR_CHARS: usize = 300;

/// 没有画布连上来时的摘要（原文照 canvas-state.ts:190-193，逐字一致）。
///
/// ★ 为什么不是一句「unknown」：模型要据此**行动**（请用户打开工作台）。
///   只说「没连上」它只会干等；说清「去画廊页/右侧工作室页切到无限画布」，它就能把话转给用户。
pub const NOT_CONNECTED_DIGEST: &str = "Image-gen workbench canvas: not connected. \
No image-gen workbench infinite canvas is open right now. If the user refers to a canvas, \
drawings, or a sketch, ask them to open the image-gen workbench (gallery tab or right-sidebar \
studio tab) and switch it to the infinite canvas view.";

// ─────────────────────────────── 错误 ───────────────────────────────

/// 一条校验失败。**必须带字段路径** —— 这是本模块的核心契约。
///
/// ★ 为什么不是笼统的「格式无效」：调用方是前端和一个正在调试的人。
///   「invalid-canvas-state」只能告诉他「你错了」，`nodes[3].width` 才能告诉他改哪。
///   TS 那边全是一个哨兵异常（canvas-state-route.ts:84 `class InvalidPush`），
///   对外只剩一个 400 码；这一层刻意记住路径，代价是多一个字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasStateError {
    /// 出错的字段路径，例如 `clientInstance` / `nodes[3].width` / `selection.items`。
    pub field: String,
    /// 给人看的原因（中文），带上收到的值和允许的范围。
    pub reason: String,
}

impl CanvasStateError {
    pub fn new(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { field: field.into(), reason: reason.into() }
    }
}

impl fmt::Display for CanvasStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "canvas-state 字段 `{}` 不合法：{}", self.field, self.reason)
    }
}

impl std::error::Error for CanvasStateError {}

// ─────────────────────────────── 类型 ───────────────────────────────

/// 一个形状对模型呈现的**粗粒度**类型。
///
/// ★ 为什么不是 tldraw 的原生类型（highlight / line / …）：模型不需要知道
///   「这是 highlight 还是 draw」—— 它需要知道「这是手画的」。tldraw 类型到这几档的映射
///   在 client/tl/canvas-sync.ts:28-41，这里只持有映射后的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasNodeKind {
    Image,
    Draw,
    Text,
    Note,
    Geo,
    Arrow,
    Frame,
    Other,
}

impl CanvasNodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Draw => "draw",
            Self::Text => "text",
            Self::Note => "note",
            Self::Geo => "geo",
            Self::Arrow => "arrow",
            Self::Frame => "frame",
            Self::Other => "other",
        }
    }

    /// 字符串 → 枚举；不认识的就是 `None`（由调用方报错，带上可选值列表）。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "image" => Some(Self::Image),
            "draw" => Some(Self::Draw),
            "text" => Some(Self::Text),
            "note" => Some(Self::Note),
            "geo" => Some(Self::Geo),
            "arrow" => Some(Self::Arrow),
            "frame" => Some(Self::Frame),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// ★ `Default` 只为构造方便（测试里 `..Default::default()`）。语义上「不知道类型」
///   本来就该落 `other` —— 与 canvas-sync.ts:39 的 default 分支一致，不是新语义。
impl Default for CanvasNodeKind {
    fn default() -> Self {
        Self::Other
    }
}

/// 选区截图同步状态（canvas-state-route.ts:139）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionStatus {
    Preparing,
    Ready,
    Error,
}

impl SelectionStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "preparing" => Some(Self::Preparing),
            "ready" => Some(Self::Ready),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// 宿主侧的完整图片引用（照 reference-image.ts:206-227 的 parseImageAttachmentRef）。
///
/// ★ 为什么节点里要带它、而不是只带 attachmentId：跨会话以后 attachment id
///   可能解析不到（历史被裁、换了会话）。带上完整引用，`edit_image` 才不必回头翻历史
///   （canvas-tools.ts:158-166 的注释就是这个意思）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasAttachment {
    pub attachment_id: String,
    /// 只允许 image/png | image/jpeg | image/webp。
    pub media_type: String,
    pub bytes: u64,
    /// **正整数**（reference-image.ts:210 用的是 positiveInteger，0 拒）。
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_dimensions: Option<CanvasDimensions>,
}

/// 原图尺寸（缩略图/裁剪之后的「原始多大」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasDimensions {
    pub width: u32,
    pub height: u32,
}

/// 画布上的一个形状，**摘要视图**。
///
/// 字段顺序照 shared.ts:125-148。`x`/`y`/`z` 是本移植的扩展（见模块文档「与 TS 的实质差异」）。
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasNode {
    pub kind: CanvasNodeKind,
    /// 从画廊落地来的生成图，带着画廊 id。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_id: Option<String>,
    /// 对话附件 id；`edit_image` 能直接拿它当目标。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment: Option<CanvasAttachment>,
    /// 给人看的名字：图片名、geo 变体等。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// 注：存 f64 而不是 u32，是为了让 `validate()` 能抓住 NaN/∞ ——
    /// 一个 natively 构造的节点可能带 NaN，类型上就挡住它就等于**没法测**这条规则。
    /// 解析时已经四舍五入（TS 的 Math.round）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    /// 带字形状的短预览（≤ 200 字符）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// 截断后的生成提示词：模型能据此「照这个再来一张」，而不是从像素猜。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 画布坐标（**原生扩展，TS 无此字段**）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// z 序（**原生扩展，TS 无此字段**）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<i64>,
}

/// 当前选区。
///
/// ★ `items` 是**截断前缀**，不是全集：`count` 才是真实个数。
///   没有它，模型分不清「选中的是狮子那张」还是「怪物那张」—— 两张都是 1 个 image
///   （canvas-state.ts:59-66 的注释就是这个理由）。
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasSelection {
    pub count: u64,
    pub kinds: Vec<CanvasNodeKind>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<CanvasNode>,
}

/// 浏览器推上来的一份快照（校验后）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasStatePush {
    /// tldraw editor id + 随机后缀：区分同时挂着的多块画布（画廊页、右侧工作室页）。
    pub client_instance: String,
    /// 画布卸载前的最后一推是 false。
    pub connected: bool,
    /// 当前页**一共**多少个形状（`nodes` 可能被裁过）。
    pub node_count: u64,
    pub nodes: Vec<CanvasNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<CanvasSelection>,
    /// 选区截图的 data URL。**只在内存里**，见 `CanvasSelectionImage`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_image: Option<String>,
    /// 选区或选区内容一变就换（canvas-sync.ts:211-221）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_status: Option<SelectionStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_error: Option<String>,
    /// 每块画布单调递增（含最后那次断线）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    /// 客户端毫秒时间戳。
    pub updated_at: i64,
}

/// 解码后的选区截图。
///
/// ★ 为什么到这一步还不落盘：绝大多数截图几秒内就被新选区替换，或者随画布关闭而死；
///   而内容寻址的附件库**没有删除**。急着持久化 = 永久漏盘
///   （canvas-state.ts:15-21）。只有模型真的调用 `view_canvas` 那一刻才该物化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasSelectionImage {
    pub bytes: Vec<u8>,
    pub media_type: String,
}

// ─────────────────────────────── 校验 ───────────────────────────────

impl CanvasAttachment {
    fn validate(&self, path: &str) -> Result<(), CanvasStateError> {
        if self.attachment_id.is_empty() || self.attachment_id.chars().count() > MAX_ID_CHARS {
            return Err(CanvasStateError::new(
                format!("{path}.attachmentId"),
                format!(
                    "附件 id 长度必须在 1 到 {MAX_ID_CHARS} 之间（收到 {} 个字符）",
                    self.attachment_id.chars().count()
                ),
            ));
        }
        if !matches!(self.media_type.as_str(), "image/png" | "image/jpeg" | "image/webp") {
            return Err(CanvasStateError::new(
                format!("{path}.mediaType"),
                format!("只接受 image/png / image/jpeg / image/webp（收到 {:?}）", self.media_type),
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(CanvasStateError::new(
                format!("{path}.width"),
                format!("附件尺寸必须为正整数（收到 {}x{}）", self.width, self.height),
            ));
        }
        if let Some(name) = &self.name {
            if name.chars().count() > MAX_ID_CHARS {
                return Err(CanvasStateError::new(
                    format!("{path}.name"),
                    format!("名字不能超过 {MAX_ID_CHARS} 个字符"),
                ));
            }
        }
        if let Some(dimensions) = self.original_dimensions {
            if dimensions.width == 0 || dimensions.height == 0 {
                return Err(CanvasStateError::new(
                    format!("{path}.originalDimensions"),
                    format!(
                        "原图尺寸必须为正整数（收到 {}x{}）",
                        dimensions.width, dimensions.height
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl CanvasNode {
    /// 逐字段校验。**错误信息必须指到具体字段**，这是与「笼统格式无效」的分界线。
    ///
    /// ★ 为什么解析完还要再验一遍：`parse_node` 是从 JSON 走的（那里永远不会有 NaN/∞，
    ///   JSON 文本写不出这两个值），但**原生调用方可以**用结构体直接构造一个 NaN 节点。
    ///   只靠解析层的校验，等于「这条规则只对 HTTP 入口成立」—— 换个入口就漏。
    pub fn validate(&self, path: &str) -> Result<(), CanvasStateError> {
        check_optional_len(path, "galleryId", self.gallery_id.as_deref(), MAX_ID_CHARS)?;
        check_optional_len(path, "attachmentId", self.attachment_id.as_deref(), MAX_ID_CHARS)?;
        check_optional_len(path, "name", self.name.as_deref(), MAX_ID_CHARS)?;
        check_optional_len(path, "text", self.text.as_deref(), MAX_NODE_TEXT_CHARS)?;
        check_optional_len(path, "prompt", self.prompt.as_deref(), MAX_PROMPT_CHARS)?;
        check_optional_len(path, "provider", self.provider.as_deref(), MAX_PROVIDER_CHARS)?;
        check_optional_len(path, "model", self.model.as_deref(), MAX_MODEL_CHARS)?;
        check_optional_dimension(path, "width", self.width)?;
        check_optional_dimension(path, "height", self.height)?;
        check_optional_coordinate(path, "x", self.x)?;
        check_optional_coordinate(path, "y", self.y)?;
        if let Some(z) = self.z {
            if !(-MAX_ABS_Z..=MAX_ABS_Z).contains(&z) {
                return Err(CanvasStateError::new(
                    format!("{path}.z"),
                    format!("z 序必须在 -{MAX_ABS_Z} 到 {MAX_ABS_Z} 之间（收到 {z}）"),
                ));
            }
        }
        if let Some(attachment) = &self.attachment {
            attachment.validate(&format!("{path}.attachment"))?;
        }
        Ok(())
    }
}

impl CanvasStatePush {
    /// 推送级的交叉校验：长度上限、时间戳偏移、选区与节点列表之间的关系。
    ///
    /// `now_ms` 由调用方传入（不在这里读时钟）—— 这是为了让校验**是纯函数**：
    /// 同一个输入永远得到同一个结论，测试不需要造时钟。
    pub fn validate(&self, now_ms: i64) -> Result<(), CanvasStateError> {
        let instance_chars = self.client_instance.chars().count();
        if instance_chars == 0 || instance_chars > MAX_CLIENT_INSTANCE_CHARS {
            return Err(CanvasStateError::new(
                "clientInstance",
                format!(
                    "长度必须在 1 到 {MAX_CLIENT_INSTANCE_CHARS} 之间（收到 {instance_chars} 个字符）"
                ),
            ));
        }
        if self.node_count > MAX_NODE_COUNT {
            return Err(CanvasStateError::new(
                "nodeCount",
                format!("不能超过 {MAX_NODE_COUNT}（收到 {}）", self.node_count),
            ));
        }
        let skew = (i128::from(self.updated_at) - i128::from(now_ms)).abs();
        if skew > i128::from(UPDATED_AT_SKEW_MS) {
            return Err(CanvasStateError::new(
                "updatedAt",
                format!(
                    "与宿主当前时间相差超过 {} 秒（收到 {}，宿主 {}）—— 客户端时钟大概率不正",
                    UPDATED_AT_SKEW_MS / 1000,
                    self.updated_at,
                    now_ms
                ),
            ));
        }
        if self.nodes.len() > MAX_NODES {
            return Err(CanvasStateError::new(
                "nodes",
                format!(
                    "最多列 {MAX_NODES} 个节点，再多摘要就吃不下了（收到 {}）",
                    self.nodes.len()
                ),
            ));
        }
        for (index, node) in self.nodes.iter().enumerate() {
            node.validate(&format!("nodes[{index}]"))?;
        }
        if let Some(selection) = &self.selection {
            if selection.count > MAX_SELECTION_COUNT {
                return Err(CanvasStateError::new(
                    "selection.count",
                    format!("不能超过 {MAX_SELECTION_COUNT}（收到 {}）", selection.count),
                ));
            }
            if selection.kinds.len() > MAX_SELECTION_KINDS {
                return Err(CanvasStateError::new(
                    "selection.kinds",
                    format!(
                        "最多 {MAX_SELECTION_KINDS} 种类型（收到 {}）",
                        selection.kinds.len()
                    ),
                ));
            }
            if selection.items.len() > MAX_SELECTION_ITEMS {
                return Err(CanvasStateError::new(
                    "selection.items",
                    format!(
                        "是选区的截断前缀，最多 {MAX_SELECTION_ITEMS} 条（收到 {}）",
                        selection.items.len()
                    ),
                ));
            }
            if selection.items.len() as u64 > selection.count {
                return Err(CanvasStateError::new(
                    "selection.items",
                    format!(
                        "是选区的截断前缀，长度不能超过 count（items {} > count {}）",
                        selection.items.len(),
                        selection.count
                    ),
                ));
            }
            for (index, node) in selection.items.iter().enumerate() {
                node.validate(&format!("selection.items[{index}]"))?;
            }
        }
        if let Some(revision) = &self.selection_revision {
            if revision.chars().count() > MAX_SELECTION_REVISION_CHARS {
                return Err(CanvasStateError::new(
                    "selectionRevision",
                    format!("不能超过 {MAX_SELECTION_REVISION_CHARS} 个字符"),
                ));
            }
        }
        if let Some(error) = &self.selection_error {
            if error.chars().count() > MAX_SELECTION_ERROR_CHARS {
                return Err(CanvasStateError::new(
                    "selectionError",
                    format!("不能超过 {MAX_SELECTION_ERROR_CHARS} 个字符"),
                ));
            }
        }
        if let Some(sequence) = self.sequence {
            if sequence > 9_007_199_254_740_991 {
                return Err(CanvasStateError::new(
                    "sequence",
                    "必须是安全整数（≤ 2^53-1），超出范围的序号加一就不再单调",
                ));
            }
        }
        Ok(())
    }
}

// ─────────────────────────────── 解析（不可信 JSON 的边界） ───────────────────────────────

/// 校验并规范化一份不可信的推送。
///
/// 语义照 canvas-state-route.ts:74-155：
/// - **缺省可以，给了就必须对**（`optionalBoundedString` / `optionalDimension`）——
///   一个「存在但畸形」的已知字段会拒掉整份推送，因为它意味着客户端/服务端版本错位，
///   而不是「这个值本来就没有」。
/// - `null` **不算缺省**：JS 里 `record.width === undefined` 只对缺省成立，
///   `null` 会走到类型判断然后被拒。这里保持同一条线，免得「清空字段」这种写法
///   在两个端上语义不同。
pub fn parse_push(value: &Value, now_ms: i64) -> Result<CanvasStatePush, CanvasStateError> {
    let root = map_of(value, "canvasState")?;
    let push = CanvasStatePush {
        client_instance: required_bounded_string(
            root, "clientInstance", "", 1, MAX_CLIENT_INSTANCE_CHARS,
        )?,
        connected: required_bool(root, "connected", "")?,
        node_count: required_uint(root, "nodeCount", "", MAX_NODE_COUNT)?,
        nodes: parse_nodes(root)?,
        selection: parse_selection(root)?,
        selection_image: match root.get("selectionImage") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        CanvasStateError::new(
                            "selectionImage",
                            "必须是字符串（data:image/...;base64,... 的 data URL）",
                        )
                    })?
                    .to_owned(),
            ),
        },
        selection_revision: optional_bounded_string(
            root, "selectionRevision", "", MAX_SELECTION_REVISION_CHARS,
        )?,
        selection_status: match root.get("selectionStatus") {
            None => None,
            Some(value) => {
                let text = value
                    .as_str()
                    .ok_or_else(|| CanvasStateError::new("selectionStatus", "必须是字符串"))?;
                Some(SelectionStatus::parse(text).ok_or_else(|| {
                    CanvasStateError::new(
                        "selectionStatus",
                        format!("只能是 preparing / ready / error（收到 {text:?}）"),
                    )
                })?)
            }
        },
        selection_error: optional_bounded_string(
            root, "selectionError", "", MAX_SELECTION_ERROR_CHARS,
        )?,
        sequence: optional_uint(root, "sequence", "")?,
        updated_at: required_timestamp(root, "updatedAt", "")?,
    };
    // 解析层已经逐字段验过；这里再走一遍是**兜底**：哪天某个 helper 被放宽，
    // 交叉规则仍然拦得住。维护成本是一次函数调用，收益是规则只有一个权威版本。
    push.validate(now_ms)?;
    Ok(push)
}

fn parse_nodes(root: &Map<String, Value>) -> Result<Vec<CanvasNode>, CanvasStateError> {
    let Some(value) = root.get("nodes") else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(CanvasStateError::new("nodes", "必须是数组"));
    };
    if items.len() > MAX_NODES {
        return Err(CanvasStateError::new(
            "nodes",
            format!(
                "最多列 {MAX_NODES} 个节点，再多摘要就吃不下了（收到 {}）",
                items.len()
            ),
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| parse_node(item, &format!("nodes[{index}]")))
        .collect()
}

fn parse_selection(root: &Map<String, Value>) -> Result<Option<CanvasSelection>, CanvasStateError> {
    let Some(value) = root.get("selection") else {
        return Ok(None);
    };
    let map = map_of(value, "selection")?;
    // TS 里 count 与 kinds 都是必填（canvas-state-route.ts:112-113）。
    let count = required_uint(map, "count", "selection", MAX_SELECTION_COUNT)?;
    let kinds_value = map
        .get("kinds")
        .ok_or_else(|| CanvasStateError::new("selection.kinds", "缺少必填字段"))?;
    let kind_items = kinds_value
        .as_array()
        .ok_or_else(|| CanvasStateError::new("selection.kinds", "必须是数组"))?;
    if kind_items.len() > MAX_SELECTION_KINDS {
        return Err(CanvasStateError::new(
            "selection.kinds",
            format!(
                "最多 {MAX_SELECTION_KINDS} 种类型（收到 {}）",
                kind_items.len()
            ),
        ));
    }
    let mut kinds = Vec::with_capacity(kind_items.len());
    for (index, item) in kind_items.iter().enumerate() {
        let path = format!("selection.kinds[{index}]");
        let text = item
            .as_str()
            .ok_or_else(|| CanvasStateError::new(&path, "必须是字符串"))?;
        kinds.push(CanvasNodeKind::parse(text).ok_or_else(|| {
            CanvasStateError::new(
                &path,
                format!(
                    "不认识的节点类型 {text:?}；可选值：{}",
                    CANVAS_NODE_KINDS.join(" / ")
                ),
            )
        })?);
    }
    let items = match map.get("items") {
        None => Vec::new(),
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| CanvasStateError::new("selection.items", "必须是数组"))?;
            if items.len() > MAX_SELECTION_ITEMS {
                return Err(CanvasStateError::new(
                    "selection.items",
                    format!(
                        "是选区的截断前缀，最多 {MAX_SELECTION_ITEMS} 条（收到 {}）",
                        items.len()
                    ),
                ));
            }
            if items.len() as u64 > count {
                return Err(CanvasStateError::new(
                    "selection.items",
                    format!(
                        "是选区的截断前缀，长度不能超过 count（items {} > count {count}）",
                        items.len()
                    ),
                ));
            }
            let mut parsed = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                parsed.push(parse_node(item, &format!("selection.items[{index}]"))?);
            }
            parsed
        }
    };
    Ok(Some(CanvasSelection { count, kinds, items }))
}

fn parse_node(value: &Value, path: &str) -> Result<CanvasNode, CanvasStateError> {
    let map = map_of(value, path)?;
    let kind_path = format!("{path}.kind");
    let kind_text = map
        .get("kind")
        .ok_or_else(|| CanvasStateError::new(&kind_path, "缺少必填字段"))?
        .as_str()
        .ok_or_else(|| CanvasStateError::new(&kind_path, "必须是字符串"))?;
    let kind = CanvasNodeKind::parse(kind_text).ok_or_else(|| {
        CanvasStateError::new(
            &kind_path,
            format!(
                "不认识的节点类型 {kind_text:?}；可选值：{}",
                CANVAS_NODE_KINDS.join(" / ")
            ),
        )
    })?;
    let attachment = match map.get("attachment") {
        None => None,
        Some(value) => Some(parse_attachment(value, &format!("{path}.attachment"))?),
    };
    let node = CanvasNode {
        kind,
        gallery_id: optional_bounded_string(map, "galleryId", path, MAX_ID_CHARS)?,
        attachment_id: optional_bounded_string(map, "attachmentId", path, MAX_ID_CHARS)?,
        attachment,
        name: optional_bounded_string(map, "name", path, MAX_ID_CHARS)?,
        width: optional_dimension(map, "width", path)?,
        height: optional_dimension(map, "height", path)?,
        text: optional_bounded_string(map, "text", path, MAX_NODE_TEXT_CHARS)?,
        prompt: optional_bounded_string(map, "prompt", path, MAX_PROMPT_CHARS)?,
        provider: optional_bounded_string(map, "provider", path, MAX_PROVIDER_CHARS)?,
        model: optional_bounded_string(map, "model", path, MAX_MODEL_CHARS)?,
        x: optional_coordinate(map, "x", path)?,
        y: optional_coordinate(map, "y", path)?,
        z: optional_integer(map, "z", path, MAX_ABS_Z)?,
    };
    node.validate(path)?;
    Ok(node)
}

fn parse_attachment(value: &Value, path: &str) -> Result<CanvasAttachment, CanvasStateError> {
    let map = map_of(value, path)?;
    let media_path = format!("{path}.mediaType");
    let media_type = map
        .get("mediaType")
        .ok_or_else(|| CanvasStateError::new(&media_path, "缺少必填字段"))?
        .as_str()
        .ok_or_else(|| CanvasStateError::new(&media_path, "必须是字符串"))?
        .to_owned();
    let attachment = CanvasAttachment {
        attachment_id: required_bounded_string(map, "attachmentId", path, 1, MAX_ID_CHARS)?,
        media_type,
        bytes: required_uint(map, "bytes", path, u64::MAX)?,
        width: required_positive_u32(map, "width", path)?,
        height: required_positive_u32(map, "height", path)?,
        name: optional_bounded_string(map, "name", path, MAX_ID_CHARS)?,
        original_dimensions: match map.get("originalDimensions") {
            None => None,
            Some(value) => {
                let dimensions_path = format!("{path}.originalDimensions");
                let dimensions = map_of(value, &dimensions_path)?;
                Some(CanvasDimensions {
                    width: required_positive_u32(dimensions, "width", &dimensions_path)?,
                    height: required_positive_u32(dimensions, "height", &dimensions_path)?,
                })
            }
        },
    };
    attachment.validate(path)?;
    Ok(attachment)
}

/// 解码选区截图 data URL（canvas-state-route.ts:158-175）。
///
/// ★ 为什么自己解而不是把 data URL 原样收下：`view_canvas` 要把它变成附件、
///   `edit_image` 要把它交给 provider —— 两处都需要**字节**，而且都需要在
///   真正消费之前就知道它是不是图。收字符串等于把「是不是图」的判断推给下游。
///
/// ★ 字符集限标准 base64（不含 base64url 的 `-` / `_`）：data URL 里出现那两个字符
///   是畸形输入，而宽松的解码器会静默接受，最后得到一张打不开的图。
///   （比 TS 略严一处：TS 允许无 padding，这里要求规范 padding —— 浏览器
///   `canvas.toDataURL()` 一定带 padding，这个差异落在「更早报错」而不是「拒真图」。）
///
/// 体积上限**不在这里**：它属于附件层配置（route 的 `maxImageBytes`），
/// 由调用方拿到字节后自己判 —— 两个上限写在两处，迟早漂移。
pub fn decode_selection_image(data_url: &str) -> Result<CanvasSelectionImage, CanvasStateError> {
    const PREFIXES: &[(&str, &str)] = &[
        ("data:image/png;base64,", "image/png"),
        ("data:image/jpeg;base64,", "image/jpeg"),
        ("data:image/webp;base64,", "image/webp"),
    ];
    let Some((media_type, payload)) = PREFIXES
        .iter()
        .find_map(|(prefix, media)| data_url.strip_prefix(prefix).map(|rest| (*media, rest)))
    else {
        return Err(CanvasStateError::new(
            "selectionImage",
            "必须是以 data:image/png;base64, / image/jpeg / image/webp 开头的 data URL",
        ));
    };
    if payload.is_empty() {
        return Err(CanvasStateError::new("selectionImage", "base64 内容为空"));
    }
    let bytes = BASE64.decode(payload).map_err(|_| {
        CanvasStateError::new(
            "selectionImage",
            "base64 无法解码（只接受标准 base64 字符集与规范 padding，不接受 base64url）",
        )
    })?;
    if bytes.is_empty() {
        return Err(CanvasStateError::new("selectionImage", "base64 解出来是 0 字节"));
    }
    Ok(CanvasSelectionImage { bytes, media_type: media_type.to_owned() })
}

// ─────────────────────────────── 镜子 ───────────────────────────────

/// 一面画布在宿主侧的镜像（校验后的样子）。
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasMirrorEntry {
    pub client_instance: String,
    pub node_count: u64,
    pub nodes: Vec<CanvasNode>,
    pub selection_count: u64,
    pub selection_kinds: Vec<CanvasNodeKind>,
    pub selection_items: Vec<CanvasNode>,
    /// 选区身份签名：个数 + 类型 + 逐条身份（名字、附件 id、尺寸、文本）。
    ///
    /// ★ 为什么不能只用 count+kinds 当签名：「选中的是一张 1024x1024 的图」
    ///   对狮子和怪物是完全一样的签名。签名一样就会沿用**上一张**截图 ——
    ///   模型看到的是狮子，用户选的是怪物，然后它照着狮子改。签名必须携带身份。
    pub selection_signature: String,
    pub selection_image: Option<CanvasSelectionImage>,
    pub selection_status: Option<SelectionStatus>,
    pub selection_error: Option<String>,
    /// 镜像收到的时刻（算摘要里的「updated N ago」）。
    pub received_at_ms: i64,
    /// 单调递增的应用序号；`latest()` 取最大的那个。
    pub seq: u64,
    /// 客户端声明的更新时间。
    pub updated_at: i64,
}

/// 应用一份推送的结果。
///
/// ★ 为什么要区分三种结果、而不是像 TS 那样返回 void：TS 的镜像没有返回值，
///   测试只能「推完再看状态」；而「被旧的序号挡回去」和「断线删掉了」是两种完全不同的
///   正常情况，调用方（和测试）需要能区分它们，而不必靠猜。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// 已写入镜像。
    Applied,
    /// 序号不比已见的小，整份丢弃（旧上传晚到）。
    StaleSequence,
    /// 断线推送：实例已从镜像移除（墓碑仍在）。
    Disconnected,
}

#[derive(Debug, Clone, Copy)]
struct SequenceStamp {
    value: u64,
    received_at_ms: i64,
}

/// 一块画布（或同时挂着的几块）的宿主侧镜像。
///
/// 一个进程里可能同时开着：画廊页的无限画布、右侧工作室页的无限画布。
/// 每块用各自的 `clientInstance` 推，`latest()` 读**最近应用**的那块 —— 那通常就是
/// 用户正在看的那块。
#[derive(Debug, Default)]
pub struct CanvasMirror {
    entries: BTreeMap<String, CanvasMirrorEntry>,
    sequences: BTreeMap<String, SequenceStamp>,
    next_seq: u64,
}

impl CanvasMirror {
    pub fn new() -> Self {
        Self::default()
    }

    /// 应用一份已校验的推送。
    pub fn apply(
        &mut self,
        push: &CanvasStatePush,
        selection_image: Option<CanvasSelectionImage>,
        now_ms: i64,
    ) -> ApplyOutcome {
        self.prune_sequences(now_ms);

        // 序号先于一切判断：连断线推送也要占住序号，
        // 否则一个晚到的「connected:true」就能把刚关掉的画布复活。
        if let Some(sequence) = push.sequence {
            if let Some(previous) = self.sequences.get(&push.client_instance) {
                if sequence <= previous.value {
                    return ApplyOutcome::StaleSequence;
                }
            }
            self.sequences.insert(
                push.client_instance.clone(),
                SequenceStamp { value: sequence, received_at_ms: now_ms },
            );
        }

        if !push.connected {
            self.entries.remove(&push.client_instance);
            return ApplyOutcome::Disconnected;
        }

        let selection_count = push.selection.as_ref().map(|s| s.count).unwrap_or(0);
        let selection_kinds = push
            .selection
            .as_ref()
            .map(|s| s.kinds.clone())
            .unwrap_or_default();
        let selection_items = push
            .selection
            .as_ref()
            .map(|s| s.items.clone())
            .unwrap_or_default();
        let selection_signature =
            selection_signature(push, selection_count, &selection_kinds, &selection_items);

        // 选区没变就留着上一张截图：用户只是挪了下画布上的另一个形状，
        // 不该让 `view_canvas` 突然「没有截图」。正在重算（preparing）时必须丢，
        // 否则模型会把上一张旧图当成本次选区。
        let kept_image = if push.selection_status == Some(SelectionStatus::Preparing) {
            None
        } else {
            self.entries.get(&push.client_instance).and_then(|previous| {
                if previous.selection_signature == selection_signature {
                    previous.selection_image.clone()
                } else {
                    None
                }
            })
        };

        self.next_seq += 1;
        self.entries.insert(
            push.client_instance.clone(),
            CanvasMirrorEntry {
                client_instance: push.client_instance.clone(),
                node_count: push.node_count,
                nodes: push.nodes.clone(),
                selection_count,
                selection_kinds,
                selection_items,
                selection_signature,
                selection_image: selection_image.or(kept_image),
                selection_status: push.selection_status,
                selection_error: push.selection_error.clone(),
                received_at_ms: now_ms,
                seq: self.next_seq,
                updated_at: push.updated_at,
            },
        );
        ApplyOutcome::Applied
    }

    /// 最近应用的那一块画布。
    pub fn latest(&self) -> Option<&CanvasMirrorEntry> {
        self.entries.values().max_by_key(|entry| entry.seq)
    }

    /// 最近那块画布的选区截图字节（若有）。
    pub fn latest_selection_image(&self) -> Option<&CanvasSelectionImage> {
        self.latest().and_then(|entry| entry.selection_image.as_ref())
    }

    pub fn connected(&self) -> bool {
        !self.entries.is_empty()
    }

    /// 模型/系统提示看的那段摘要。
    pub fn digest(&self, now_ms: i64) -> String {
        let Some(entry) = self.latest() else {
            return NOT_CONNECTED_DIGEST.to_owned();
        };
        let mut lines: Vec<String> = Vec::new();

        // 类型分布按**首次出现顺序**输出（不是字典序）：与 TS 的 Map 迭代顺序一致，
        // 同一份推送在两个端上摘要逐字相同，对照时不用脑补排序。
        let mut kind_counts: Vec<(CanvasNodeKind, usize)> = Vec::new();
        for node in &entry.nodes {
            match kind_counts.iter_mut().find(|(kind, _)| *kind == node.kind) {
                Some((_, count)) => *count += 1,
                None => kind_counts.push((node.kind, 1)),
            }
        }
        let breakdown = kind_counts
            .iter()
            .map(|(kind, count)| {
                format!("{count} {}{}", kind.as_str(), if *count == 1 { "" } else { "s" })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let shapes = format!(
            "{} shape{}",
            entry.node_count,
            if entry.node_count == 1 { "" } else { "s" }
        );
        let age_text = age_text(now_ms, entry.received_at_ms);
        lines.push(format!(
            "Image-gen workbench canvas: {shapes}{}, updated {age_text}.",
            if breakdown.is_empty() { String::new() } else { format!(" ({breakdown})") }
        ));

        for node in entry.nodes.iter().take(DIGEST_NODE_LIMIT) {
            lines.push(format!("- {}", describe_node(node)));
        }
        if entry.nodes.len() > DIGEST_NODE_LIMIT {
            lines.push(format!(
                "- ... {} more shapes omitted",
                entry.nodes.len() - DIGEST_NODE_LIMIT
            ));
        }
        let unlisted = entry.node_count.saturating_sub(entry.nodes.len() as u64);
        if unlisted > 0 {
            lines.push(format!("- ({unlisted} further shapes not itemized)"));
        }

        if entry.selection_count == 0 {
            lines.push(
                "Selection: none. Ask the user to select shapes on the canvas when they want you to work on something specific."
                    .to_owned(),
            );
            return lines.join("\n");
        }

        let kinds = if entry.selection_kinds.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                entry
                    .selection_kinds
                    .iter()
                    .map(|kind| kind.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        lines.push(format!(
            "Selection: {} shape{}{kinds}.",
            entry.selection_count,
            if entry.selection_count == 1 { "" } else { "s" }
        ));
        for item in entry.selection_items.iter().take(DIGEST_SELECTION_LIMIT) {
            lines.push(format!("- selected: {}", describe_node(item)));
        }
        if entry.selection_items.len() > DIGEST_SELECTION_LIMIT {
            lines.push(format!(
                "- ... {} more selected shapes omitted",
                entry.selection_items.len() - DIGEST_SELECTION_LIMIT
            ));
        }
        let unlisted_selection = entry
            .selection_count
            .saturating_sub(entry.selection_items.len() as u64);
        if unlisted_selection > 0 {
            lines.push(format!(
                "- ({unlisted_selection} further selected shapes not itemized)"
            ));
        }

        let screenshot = match (&entry.selection_image, &entry.selection_error) {
            (Some(_), _) => "A screenshot of the selection is available; call view_canvas to see it. edit_image with source=canvas_selection uses separately synchronized originals, including images from earlier conversations and imports, plus the screenshot for mixed selections. Provider reference-count limits still apply.",
            (None, Some(error)) => {
                // ★ 这几句是给模型的行为指令，不是日志：它必须去让用户重试，
                //   而不是自作主张说「只有图没有笔迹所以看不见」。
                lines.push(format!(
                    "Selection synchronization failed: {error}. Ask the user to retry using the canvas status bar. Do not claim that image-only selections are invisible or suggest adding a stroke."
                ));
                "The selection preview and original images are being prepared. Wait for the canvas status bar to report ready, then retry."
            }
            (None, None) => {
                "The selection preview and original images are being prepared. Wait for the canvas status bar to report ready, then retry."
            }
        };
        lines.push(screenshot.to_owned());
        if entry.selection_image.is_some() {
            if let Some(error) = &entry.selection_error {
                lines.push(format!(
                    "The preview is available, but original synchronization failed: {error}. Editing must not silently omit these references."
                ));
            }
        }
        lines.join("\n")
    }

    fn prune_sequences(&mut self, now_ms: i64) {
        self.sequences
            .retain(|_, stamp| now_ms.saturating_sub(stamp.received_at_ms) <= SEQUENCE_TOMBSTONE_MS);
    }
}

/// 会话级的画布镜像集合。
///
/// ★ 为什么镜像要按会话分家：画布是**会话级**的临时工作区。两个会话共用一面镜子，
///   A 会话的画布会出现在 B 会话的摘要里 —— 模型会以为用户在另一个窗口选中的图
///   是给自己看的。TS 那边一台宿主只服务一条对话，没有这个维度；原生端有。
///
/// ★ 隔离**只靠这个键**：`session_id` 从哪来、可不可信，是调用方的事（本模块不做权限）。
///   把令牌/身份判断塞进来的代价，是这一层要认识「谁是谁」—— 那是越界。
///   空的 `session_id` 会落到同一个桶里，调用方不该传空值；`forget_session` 用来回收。
#[derive(Debug, Default)]
pub struct CanvasStateStore {
    sessions: BTreeMap<String, CanvasMirror>,
}

impl CanvasStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 给某个会话应用一份推送。
    pub fn apply(
        &mut self,
        session_id: &str,
        push: &CanvasStatePush,
        selection_image: Option<CanvasSelectionImage>,
        now_ms: i64,
    ) -> ApplyOutcome {
        self.sessions
            .entry(session_id.to_owned())
            .or_default()
            .apply(push, selection_image, now_ms)
    }

    pub fn mirror(&self, session_id: &str) -> Option<&CanvasMirror> {
        self.sessions.get(session_id)
    }

    pub fn latest(&self, session_id: &str) -> Option<&CanvasMirrorEntry> {
        self.sessions.get(session_id).and_then(CanvasMirror::latest)
    }

    pub fn connected(&self, session_id: &str) -> bool {
        self.sessions
            .get(session_id)
            .is_some_and(CanvasMirror::connected)
    }

    pub fn latest_selection_image(&self, session_id: &str) -> Option<&CanvasSelectionImage> {
        self.sessions
            .get(session_id)
            .and_then(CanvasMirror::latest_selection_image)
    }

    /// 摘要。没有这个会话（或还没推过）时回「未连接」那段话，而不是空串 ——
    /// 模型拿到空串只会沉默，拿到那段话会请用户去打开工作台。
    pub fn digest(&self, session_id: &str, now_ms: i64) -> String {
        match self.sessions.get(session_id) {
            Some(mirror) => mirror.digest(now_ms),
            None => NOT_CONNECTED_DIGEST.to_owned(),
        }
    }

    /// `canvas_state` 工具的返回值（照 canvas-tools.ts:40-61 的输出 schema）。
    pub fn summary(&self, session_id: &str, now_ms: i64) -> CanvasStateSummary {
        let entry = self.latest(session_id);
        CanvasStateSummary {
            digest: self.digest(session_id, now_ms),
            connected: entry.is_some(),
            node_count: entry.map(|entry| entry.node_count).unwrap_or(0),
            selection_count: entry.map(|entry| entry.selection_count).unwrap_or(0),
            has_selection_image: entry
                .and_then(|entry| entry.selection_image.as_ref())
                .is_some(),
        }
    }

    /// 回收一个会话的全部镜像（会话结束 / 换了画布实例时调用）。
    pub fn forget_session(&mut self, session_id: &str) -> bool {
        self.sessions.remove(session_id).is_some()
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
}

/// 给模型看的摘要。**只有聚合数字**，不逐点列坐标。
///
/// ★ 为什么摘要里没有 x/y/z 也不带节点数组：模型的任务是「画布上有什么、
///   选了几个、能不能看图」，不是重建场景。几万个坐标点既吃上下文又没用；
///   真要看像素，`view_canvas` 给截图，那才是它该用的通道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasStateSummary {
    pub digest: String,
    pub connected: bool,
    pub node_count: u64,
    pub selection_count: u64,
    pub has_selection_image: bool,
}

impl CanvasStateSummary {
    /// 键名照 canvas-tools.ts:42-48（输出 schema 是 `additionalProperties: false`，
    /// 多一个键客户端就会拒，所以这里必须逐字对齐）。
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "digest": self.digest,
            "connected": self.connected,
            "nodeCount": self.node_count,
            "selectionCount": self.selection_count,
            "hasSelectionImage": self.has_selection_image,
        })
    }
}

// ─────────────────────────────── 摘要文本 ───────────────────────────────

/// 选区身份签名（canvas-state.ts:64-66）。
///
/// 给了 `selectionRevision` 就用「revision + count」，否则用「count + kinds + items」。
/// 两种口径都**包含身份**，只是 revision 那种把身份判断交给客户端。
fn selection_signature(
    push: &CanvasStatePush,
    count: u64,
    kinds: &[CanvasNodeKind],
    items: &[CanvasNode],
) -> String {
    match push.selection_revision.as_ref() {
        Some(revision) => serde_json::to_string(&(revision, count)).unwrap_or_default(),
        None => serde_json::to_string(&(count, kinds, items)).unwrap_or_default(),
    }
}

/// 秒数 → 「just now」/「Ns ago」/「Nmin ago」（canvas-state.ts:201-202）。
fn age_text(now_ms: i64, received_at_ms: i64) -> String {
    let seconds = ((now_ms.saturating_sub(received_at_ms)).max(0) as f64 / 1000.0).round() as i64;
    if seconds < 5 {
        "just now".to_owned()
    } else if seconds < 90 {
        format!("{seconds}s ago")
    } else {
        format!("{}min ago", (seconds as f64 / 60.0).round() as i64)
    }
}

/// 一个形状 → 一行人话（canvas-state.ts:68-94 逐字对应）。
///
/// ★ 为什么图片那行要带 provider/model/prompt：模型能据此「照这个再来一张」，
///   而不是从像素反推提示词 —— 后者永远猜不准，而且会把用户的原始意图改掉。
/// ★ 为什么这里**不打印坐标**：摘要的读者是模型，它要的是「有什么」。
fn describe_node(node: &CanvasNode) -> String {
    match node.kind {
        CanvasNodeKind::Image => {
            let mut parts: Vec<String> = vec!["image".to_owned()];
            if let (Some(width), Some(height)) = (node.width, node.height) {
                parts.push(format!(
                    "{}x{}",
                    format_dimension(width),
                    format_dimension(height)
                ));
            }
            if let Some(name) = node.name.as_deref() {
                if !name.is_empty() {
                    parts.push(format!("\"{name}\""));
                }
            }
            if let Some(attachment) = node.attachment_id.as_deref() {
                if !attachment.is_empty() {
                    parts.push(format!("conversation attachment {attachment}"));
                }
            }
            if let Some(provider) = node.provider.as_deref() {
                if !provider.is_empty() {
                    let mut generated = format!("generated by {provider}");
                    if let Some(model) = node.model.as_deref() {
                        if !model.is_empty() {
                            generated.push('/');
                            generated.push_str(model);
                        }
                    }
                    parts.push(generated);
                }
            }
            if let Some(prompt) = node.prompt.as_deref() {
                if !prompt.is_empty() {
                    parts.push(format!("prompt \"{prompt}\""));
                }
            }
            parts.join(" ")
        }
        CanvasNodeKind::Draw => "draw (freehand stroke)".to_owned(),
        CanvasNodeKind::Text | CanvasNodeKind::Note => {
            let preview = node
                .text
                .as_deref()
                .filter(|text| !text.is_empty())
                .map(|text| format!("\"{text}\""))
                .unwrap_or_else(|| "(empty)".to_owned());
            format!("{} {preview}", node.kind.as_str())
        }
        CanvasNodeKind::Geo => match node.name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => format!("shape {name}"),
            None => "shape".to_owned(),
        },
        _ => node.kind.as_str().to_owned(),
    }
}

/// 尺寸 → 字符串：整数值不显示 `.0`（TS 里是四舍五入过的 number，输出就是 "1024"）。
fn format_dimension(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

// ─────────────────────────────── 字段读取小工具 ───────────────────────────────

fn join_field(parent: &str, key: &str) -> String {
    if parent.is_empty() { key.to_owned() } else { format!("{parent}.{key}") }
}

fn map_of<'a>(value: &'a Value, path: &str) -> Result<&'a Map<String, Value>, CanvasStateError> {
    value
        .as_object()
        .ok_or_else(|| CanvasStateError::new(path, "必须是 JSON 对象"))
}

/// 按 JS 的 `Number.isInteger` 语义取整数。
///
/// ★ 为什么接受「3.0」这种整值浮点：JS 里 `Number.isInteger(3.0)` 是 true，
///   而 `JSON.stringify(3.0)` 会写成 "3"。若这里只认内部整数表示，
///   一个用 `3.0` 写死的客户端会被拒，而它在浏览器里完全正常。
/// ★ 超过 2^53 的数在 JSON 里本来就不精确（JS 也是），直接当非整数拒掉。
fn integer_value(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > 9_007_199_254_740_992.0 {
        return None;
    }
    Some(number as i64)
}

fn required_bool(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<bool, CanvasStateError> {
    let path = join_field(parent, key);
    map.get(key)
        .ok_or_else(|| CanvasStateError::new(&path, "缺少必填字段"))?
        .as_bool()
        .ok_or_else(|| CanvasStateError::new(&path, "必须是布尔值"))
}

fn bounded_string(
    value: &Value,
    path: &str,
    min: usize,
    max: usize,
) -> Result<String, CanvasStateError> {
    let text = value
        .as_str()
        .ok_or_else(|| CanvasStateError::new(path, "必须是字符串"))?;
    // 按字符数（不是字节）：上限的语义是「给模型看的长度」，
    // 一个汉字在 UTF-8 里占 3 字节，按字节算会把中文提前截死。
    let length = text.chars().count();
    if length < min || length > max {
        return Err(CanvasStateError::new(
            path,
            format!("长度必须在 {min} 到 {max} 个字符之间（收到 {length}）"),
        ));
    }
    Ok(text.to_owned())
}

fn required_bounded_string(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
    min: usize,
    max: usize,
) -> Result<String, CanvasStateError> {
    let path = join_field(parent, key);
    let value = map
        .get(key)
        .ok_or_else(|| CanvasStateError::new(&path, "缺少必填字段"))?;
    bounded_string(value, &path, min, max)
}

/// 缺省可以；给了就必须是对的长度。`null` 不算缺省（见 `parse_push` 的文档）。
fn optional_bounded_string(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
    max: usize,
) -> Result<Option<String>, CanvasStateError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    let path = join_field(parent, key);
    if value.is_null() {
        return Err(CanvasStateError::new(
            &path,
            "允许缺省；但 null 不算缺省 —— 要去掉这个值就别发这个键",
        ));
    }
    bounded_string(value, &path, 0, max).map(Some)
}

fn required_uint(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
    max: u64,
) -> Result<u64, CanvasStateError> {
    let path = join_field(parent, key);
    let value = map
        .get(key)
        .ok_or_else(|| CanvasStateError::new(&path, "缺少必填字段"))?;
    let number =
        integer_value(value).ok_or_else(|| CanvasStateError::new(&path, "必须是非负整数"))?;
    if number < 0 {
        return Err(CanvasStateError::new(
            &path,
            format!("必须是非负整数（收到 {number}）"),
        ));
    }
    let number = number as u64;
    if number > max {
        return Err(CanvasStateError::new(
            &path,
            format!("不能超过 {max}（收到 {number}）"),
        ));
    }
    Ok(number)
}

fn optional_uint(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<Option<u64>, CanvasStateError> {
    let path = join_field(parent, key);
    match map.get(key) {
        None => Ok(None),
        Some(value) => {
            let number = integer_value(value)
                .ok_or_else(|| CanvasStateError::new(&path, "必须是非负整数"))?;
            if number < 0 {
                return Err(CanvasStateError::new(
                    &path,
                    format!("必须是非负整数（收到 {number}）"),
                ));
            }
            Ok(Some(number as u64))
        }
    }
}

fn required_positive_u32(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<u32, CanvasStateError> {
    let path = join_field(parent, key);
    let value = map
        .get(key)
        .ok_or_else(|| CanvasStateError::new(&path, "缺少必填字段"))?;
    let number =
        integer_value(value).ok_or_else(|| CanvasStateError::new(&path, "必须是正整数"))?;
    if number < 1 || number > i64::from(u32::MAX) {
        return Err(CanvasStateError::new(
            &path,
            format!("必须是正整数（收到 {number}）"),
        ));
    }
    Ok(number as u32)
}

fn required_timestamp(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<i64, CanvasStateError> {
    let path = join_field(parent, key);
    let value = map
        .get(key)
        .ok_or_else(|| CanvasStateError::new(&path, "缺少必填字段"))?;
    let number = integer_value(value)
        .ok_or_else(|| CanvasStateError::new(&path, "必须是毫秒时间戳（非负整数）"))?;
    if number < 0 {
        return Err(CanvasStateError::new(
            &path,
            format!("必须是毫秒时间戳（非负整数，收到 {number}）"),
        ));
    }
    Ok(number)
}

fn optional_dimension(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<Option<f64>, CanvasStateError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    let path = join_field(parent, key);
    let number = value
        .as_f64()
        .ok_or_else(|| CanvasStateError::new(&path, "尺寸必须是数字"))?;
    if !number.is_finite() || !(0.0..=MAX_DIMENSION).contains(&number) {
        return Err(CanvasStateError::new(
            &path,
            format!("尺寸必须是 0 到 {MAX_DIMENSION} 之间的有限数（收到 {number}）"),
        ));
    }
    // 照 TS 的 Math.round：像素尺寸是整数，小数只会让下游比较变得不可预测。
    Ok(Some(number.round()))
}

fn optional_coordinate(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
) -> Result<Option<f64>, CanvasStateError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    let path = join_field(parent, key);
    let number = value
        .as_f64()
        .ok_or_else(|| CanvasStateError::new(&path, "坐标必须是数字"))?;
    if !number.is_finite() || number.abs() > MAX_ABS_COORD {
        return Err(CanvasStateError::new(
            &path,
            format!("坐标必须是有限数且绝对值不超过 {MAX_ABS_COORD}（收到 {number}）"),
        ));
    }
    // 坐标保留小数：tldraw 的缩放/旋转本来就会产生亚像素位置，四舍五入会累积漂移。
    Ok(Some(number))
}

fn optional_integer(
    map: &Map<String, Value>,
    key: &str,
    parent: &str,
    abs_limit: i64,
) -> Result<Option<i64>, CanvasStateError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    let path = join_field(parent, key);
    let number =
        integer_value(value).ok_or_else(|| CanvasStateError::new(&path, "必须是整数（图层序不能是小数）"))?;
    if !(-abs_limit..=abs_limit).contains(&number) {
        return Err(CanvasStateError::new(
            &path,
            format!("必须在 -{abs_limit} 到 {abs_limit} 之间（收到 {number}）"),
        ));
    }
    Ok(Some(number))
}

fn check_optional_len(
    path: &str,
    key: &str,
    value: Option<&str>,
    max: usize,
) -> Result<(), CanvasStateError> {
    let Some(text) = value else {
        return Ok(());
    };
    let length = text.chars().count();
    if length > max {
        return Err(CanvasStateError::new(
            format!("{path}.{key}"),
            format!("不能超过 {max} 个字符（收到 {length}）"),
        ));
    }
    Ok(())
}

fn check_optional_dimension(
    path: &str,
    key: &str,
    value: Option<f64>,
) -> Result<(), CanvasStateError> {
    let Some(number) = value else {
        return Ok(());
    };
    if !number.is_finite() || !(0.0..=MAX_DIMENSION).contains(&number) {
        return Err(CanvasStateError::new(
            format!("{path}.{key}"),
            format!("尺寸必须是 0 到 {MAX_DIMENSION} 之间的有限数（收到 {number}）"),
        ));
    }
    Ok(())
}

fn check_optional_coordinate(
    path: &str,
    key: &str,
    value: Option<f64>,
) -> Result<(), CanvasStateError> {
    let Some(number) = value else {
        return Ok(());
    };
    if !number.is_finite() || number.abs() > MAX_ABS_COORD {
        return Err(CanvasStateError::new(
            format!("{path}.{key}"),
            format!("坐标必须是有限数且绝对值不超过 {MAX_ABS_COORD}（收到 {number}）"),
        ));
    }
    Ok(())
}

// ─────────────────────────────── 测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 固定「现在」：所有校验都带时间，测试一旦读真时钟就会在别的时区/坏钟上飘。
    const NOW: i64 = 1_700_000_000_000;

    fn base_push() -> Value {
        json!({
            "clientInstance": "editor-1",
            "connected": true,
            "nodeCount": 3,
            "nodes": [
                {
                    "kind": "image",
                    "attachmentId": "att-1",
                    "name": "lion.png",
                    "width": 1024,
                    "height": 1024,
                    "prompt": "a lion",
                    "provider": "google",
                    "model": "imagen-4"
                },
                { "kind": "draw" },
                { "kind": "note", "text": "warmer", "x": 120.0, "y": -40.5, "z": 3 }
            ],
            "selection": {
                "count": 1,
                "kinds": ["image"],
                "items": [{ "kind": "image", "attachmentId": "att-1" }]
            },
            "sequence": 1,
            "updatedAt": NOW
        })
    }

    fn expect_field(value: Value, field: &str) {
        let error = parse_push(&value, NOW).expect_err("这份推送本该被拒");
        assert_eq!(error.field, field, "完整的错误是：{error}");
    }

    fn push_at(sequence: u64, now_ms: i64) -> CanvasStatePush {
        let mut value = base_push();
        value["sequence"] = json!(sequence);
        value["updatedAt"] = json!(now_ms);
        parse_push(&value, now_ms).expect("这份推送本该通过")
    }

    // ── 正常路径 ──

    #[test]
    fn accepts_a_normal_push_and_reads_it_back_unchanged() {
        let push = parse_push(&base_push(), NOW).expect("正常推送应当通过");
        assert_eq!(push.client_instance, "editor-1");
        assert_eq!(push.node_count, 3);
        assert_eq!(push.nodes.len(), 3);
        assert_eq!(push.nodes[0].kind, CanvasNodeKind::Image);
        assert_eq!(push.nodes[0].width, Some(1024.0));
        assert_eq!(push.nodes[0].height, Some(1024.0));
        assert_eq!(push.nodes[0].prompt.as_deref(), Some("a lion"));
        assert_eq!(push.nodes[2].text.as_deref(), Some("warmer"));
        assert_eq!(push.nodes[2].x, Some(120.0));
        assert_eq!(push.nodes[2].y, Some(-40.5));
        assert_eq!(push.nodes[2].z, Some(3));

        let selection = push.selection.as_ref().expect("选区");
        assert_eq!(selection.count, 1);
        assert_eq!(selection.kinds, vec![CanvasNodeKind::Image]);
        assert_eq!(selection.items.len(), 1);
        assert_eq!(selection.items[0].attachment_id.as_deref(), Some("att-1"));

        let mut mirror = CanvasMirror::new();
        assert_eq!(mirror.apply(&push, None, NOW), ApplyOutcome::Applied);
        let entry = mirror.latest().expect("镜像里有这一块");
        assert_eq!(entry.node_count, 3);
        assert_eq!(entry.nodes.len(), 3);
        assert_eq!(entry.selection_count, 1);

        let digest = mirror.digest(NOW);
        assert!(
            digest.contains("3 shapes (1 image, 1 draw, 1 note)"),
            "摘要头不对：\n{digest}"
        );
        assert!(digest.contains("updated just now"), "摘要年龄不对：\n{digest}");
        assert!(
            digest.contains("- image 1024x1024 \"lion.png\""),
            "图片行不对：\n{digest}"
        );
        assert!(
            digest.contains("conversation attachment att-1"),
            "附件 id 没写进去：\n{digest}"
        );
        assert!(
            digest.contains("generated by google/imagen-4"),
            "生成来源没写进去：\n{digest}"
        );
        assert!(digest.contains("prompt \"a lion\""), "提示词没写进去：\n{digest}");
        assert!(
            digest.contains("Selection: 1 shape (image)."),
            "选区行不对：\n{digest}"
        );
        assert!(
            digest.contains("- selected: image conversation attachment att-1"),
            "选中项没列出来：\n{digest}"
        );
    }

    #[test]
    fn a_push_without_coordinates_is_still_accepted() {
        // TS 客户端从不推 x/y/z；兼容性靠「可选」这一条，不能靠客户端记得推。
        let push = parse_push(&base_push(), NOW).expect("无坐标推送应当通过");
        assert_eq!(push.nodes[1].x, None);
        assert_eq!(push.nodes[1].y, None);
        assert_eq!(push.nodes[1].z, None);
    }

    // ── 坐标 / 尺寸 / z 序 ──

    #[test]
    fn rejects_a_nan_coordinate_and_names_the_field() {
        let node = CanvasNode { x: Some(f64::NAN), ..CanvasNode::default() };
        let error = node.validate("nodes[0]").expect_err("NaN 坐标本该被拒");
        assert_eq!(error.field, "nodes[0].x");
        assert!(error.reason.contains("NaN"), "原因里要说清收到的是 NaN：{error}");
    }

    #[test]
    fn rejects_an_infinite_coordinate_and_names_the_field() {
        let node = CanvasNode { y: Some(f64::INFINITY), ..CanvasNode::default() };
        let error = node.validate("nodes[2]").expect_err("无穷坐标本该被拒");
        assert_eq!(error.field, "nodes[2].y");
    }

    #[test]
    fn rejects_a_coordinate_beyond_the_abs_limit() {
        // 不是 NaN，只是「明显不是真实视口内的值」—— 同样拒，免得下游几何算出怪数。
        let node = CanvasNode { x: Some(MAX_ABS_COORD + 1.0), ..CanvasNode::default() };
        let error = node.validate("nodes[0]").expect_err("超范围坐标本该被拒");
        assert_eq!(error.field, "nodes[0].x");
    }

    #[test]
    fn rejects_a_negative_or_oversized_dimension() {
        let mut negative = base_push();
        negative["nodes"][0]["width"] = json!(-1);
        expect_field(negative, "nodes[0].width");

        let mut oversized = base_push();
        oversized["nodes"][0]["height"] = json!(MAX_DIMENSION + 1.0);
        expect_field(oversized, "nodes[0].height");

        // NaN 尺寸只能从结构体进来（JSON 写不出 NaN）。
        let node = CanvasNode { width: Some(f64::NAN), ..CanvasNode::default() };
        let error = node.validate("nodes[0]").expect_err("NaN 尺寸本该被拒");
        assert_eq!(error.field, "nodes[0].width");
    }

    #[test]
    fn rejects_a_z_index_out_of_range_or_non_integer() {
        let mut too_high = base_push();
        too_high["nodes"][2]["z"] = json!(MAX_ABS_Z + 1);
        expect_field(too_high, "nodes[2].z");

        let mut fractional = base_push();
        fractional["nodes"][2]["z"] = json!(1.5);
        expect_field(fractional, "nodes[2].z");
    }

    #[test]
    fn rejects_null_where_a_value_must_be_absent_or_valid() {
        // null 不算缺省：JS 里 `=== undefined` 也只对缺省成立。
        let mut value = base_push();
        value["nodes"][0]["width"] = Value::Null;
        expect_field(value, "nodes[0].width");
    }

    // ── 数量上限 ──

    #[test]
    fn rejects_more_nodes_than_the_digest_can_hold() {
        let mut value = base_push();
        let nodes: Vec<Value> = (0..=MAX_NODES).map(|_| json!({ "kind": "other" })).collect();
        value["nodes"] = Value::Array(nodes);
        value["nodeCount"] = json!(MAX_NODES + 1);
        expect_field(value, "nodes");
    }

    #[test]
    fn rejects_a_node_count_beyond_the_hard_cap() {
        let mut value = base_push();
        value["nodeCount"] = json!(MAX_NODE_COUNT + 1);
        expect_field(value, "nodeCount");
    }

    #[test]
    fn rejects_more_selection_items_than_the_cap() {
        let mut value = base_push();
        let items: Vec<Value> = (0..=MAX_SELECTION_ITEMS)
            .map(|_| json!({ "kind": "image" }))
            .collect();
        value["selection"]["count"] = json!(MAX_SELECTION_ITEMS + 1);
        value["selection"]["items"] = Value::Array(items);
        expect_field(value, "selection.items");
    }

    #[test]
    fn rejects_selection_items_that_exceed_the_selection_count() {
        // items 是截断前缀：它不可能比 count 还长。长了就是客户端算错了。
        let mut value = base_push();
        value["selection"]["count"] = json!(0);
        expect_field(value, "selection.items");
    }

    #[test]
    fn rejects_an_unknown_node_kind() {
        let mut value = base_push();
        value["nodes"][0]["kind"] = json!("sketch");
        expect_field(value, "nodes[0].kind");
    }

    // ── 时间戳 / 序号 ──

    #[test]
    fn rejects_a_timestamp_far_from_the_host_clock() {
        let mut value = base_push();
        value["updatedAt"] = json!(NOW + UPDATED_AT_SKEW_MS + 1);
        expect_field(value, "updatedAt");
    }

    #[test]
    fn rejects_an_older_sequence_without_touching_the_mirror() {
        let mut mirror = CanvasMirror::new();
        let first = push_at(1, NOW);
        assert_eq!(mirror.apply(&first, None, NOW), ApplyOutcome::Applied);
        let newer = push_at(2, NOW + 1_000);
        assert_eq!(mirror.apply(&newer, None, NOW + 1_000), ApplyOutcome::Applied);
        let stale = push_at(1, NOW + 2_000);
        assert_eq!(
            mirror.apply(&stale, None, NOW + 2_000),
            ApplyOutcome::StaleSequence
        );
        let entry = mirror.latest().expect("旧推送不该把它删掉");
        assert_eq!(entry.updated_at, NOW + 1_000, "旧推送不该覆盖新状态");
    }

    #[test]
    fn a_sequence_tombstone_expires_after_five_minutes() {
        // 墓碑不是永久的：否则一块隔了很久重新挂载的画布，
        // 只要实例 id 撞上旧 id（前端可能复用），序号就会永远落后。
        let mut mirror = CanvasMirror::new();
        let push = push_at(1, NOW);
        assert_eq!(mirror.apply(&push, None, NOW), ApplyOutcome::Applied);
        assert_eq!(mirror.apply(&push, None, NOW), ApplyOutcome::StaleSequence);
        let later = NOW + SEQUENCE_TOMBSTONE_MS + 1;
        let replay = push_at(1, later);
        assert_eq!(mirror.apply(&replay, None, later), ApplyOutcome::Applied);
    }

    // ── 断线 ──

    #[test]
    fn a_disconnect_removes_the_canvas_and_blocks_late_uploads() {
        let mut mirror = CanvasMirror::new();
        let push = push_at(1, NOW);
        assert_eq!(mirror.apply(&push, None, NOW), ApplyOutcome::Applied);
        assert!(mirror.connected());

        // 断线那一推：只有最小字段（照 canvas-sync.ts:325 的真实形状）。
        let offline = json!({
            "clientInstance": "editor-1",
            "connected": false,
            "nodeCount": 0,
            "sequence": 3,
            "updatedAt": NOW + 1_000
        });
        let offline = parse_push(&offline, NOW + 1_000).expect("断线推送是合法的");
        assert_eq!(
            mirror.apply(&offline, None, NOW + 1_000),
            ApplyOutcome::Disconnected
        );
        assert!(!mirror.connected(), "断线后镜像里不该还有这块画布");
        assert_eq!(mirror.latest_selection_image(), None);

        // 晚到的旧上传（seq 2 < 墓碑 3）不能把画布复活。
        let late = push_at(2, NOW + 2_000);
        assert_eq!(
            mirror.apply(&late, None, NOW + 2_000),
            ApplyOutcome::StaleSequence
        );
        assert!(!mirror.connected());
    }

    // ── 选区截图 ──

    #[test]
    fn keeps_the_selection_screenshot_until_the_selection_changes() {
        let image = CanvasSelectionImage {
            bytes: vec![1, 2, 3],
            media_type: "image/png".to_owned(),
        };
        let mut mirror = CanvasMirror::new();
        let first = push_at(1, NOW);
        assert_eq!(
            mirror.apply(&first, Some(image.clone()), NOW),
            ApplyOutcome::Applied
        );
        assert!(mirror.latest_selection_image().is_some());

        // 同一选区、只是改了画布上的文字 → 截图留着（用户没换选择）。
        let mut moved = base_push();
        moved["sequence"] = json!(2);
        moved["nodes"][2]["text"] = json!("colder");
        let moved = parse_push(&moved, NOW + 1_000).expect("推送合法");
        assert_eq!(mirror.apply(&moved, None, NOW + 1_000), ApplyOutcome::Applied);
        assert!(
            mirror.latest_selection_image().is_some(),
            "选区没变时不该把截图丢掉"
        );

        // 选区换了（1 个 → 2 个）→ 旧截图必须丢：留着会让模型照着上一张改。
        let mut swapped = base_push();
        swapped["sequence"] = json!(3);
        swapped["selection"] = json!({
            "count": 2,
            "kinds": ["image", "draw"],
            "items": [
                { "kind": "image", "attachmentId": "att-2" },
                { "kind": "draw" }
            ]
        });
        let swapped = parse_push(&swapped, NOW + 2_000).expect("推送合法");
        assert_eq!(mirror.apply(&swapped, None, NOW + 2_000), ApplyOutcome::Applied);
        assert_eq!(
            mirror.latest_selection_image(),
            None,
            "换了选区就不该沿用旧截图"
        );
    }

    #[test]
    fn a_preparing_selection_never_reuses_the_previous_screenshot() {
        let image = CanvasSelectionImage {
            bytes: vec![9],
            media_type: "image/png".to_owned(),
        };
        let mut mirror = CanvasMirror::new();
        let first = push_at(1, NOW);
        assert_eq!(mirror.apply(&first, Some(image), NOW), ApplyOutcome::Applied);

        let mut preparing = base_push();
        preparing["sequence"] = json!(2);
        preparing["selectionStatus"] = json!("preparing");
        let preparing = parse_push(&preparing, NOW + 500).expect("推送合法");
        assert_eq!(
            mirror.apply(&preparing, None, NOW + 500),
            ApplyOutcome::Applied
        );
        assert_eq!(
            mirror.latest_selection_image(),
            None,
            "正在重算时留着旧图，模型会把它当成本次选区"
        );
    }

    #[test]
    fn decodes_a_png_selection_data_url_and_rejects_malformed_ones() {
        // 真实的 1x1 透明 PNG。
        let decoded = decode_selection_image(
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
        )
        .expect("合法 PNG data URL");
        assert_eq!(decoded.media_type, "image/png");
        assert_eq!(&decoded.bytes[..4], b"\x89PNG");

        for bad in [
            "https://example.com/a.png",
            "data:image/gif;base64,AAAA",
            "data:image/png;base64,",
            "data:image/png;base64,***",
        ] {
            let error = decode_selection_image(bad).expect_err("畸形 data URL 本该被拒");
            assert_eq!(error.field, "selectionImage", "输入：{bad}");
        }
    }

    // ── 会话隔离 ──

    #[test]
    fn two_sessions_never_see_each_other() {
        let mut store = CanvasStateStore::new();

        let mut session_a = base_push();
        session_a["nodeCount"] = json!(3);
        let mut session_b = base_push();
        session_b["nodeCount"] = json!(9);
        session_b["nodes"] = json!([{ "kind": "draw" }]);

        let push_a = parse_push(&session_a, NOW).expect("A 合法");
        let push_b = parse_push(&session_b, NOW).expect("B 合法");
        // 同一个 clientInstance，不同会话 —— 这正是「同名实例不能串味」的情形。
        assert_eq!(
            store.apply("session-a", &push_a, None, NOW),
            ApplyOutcome::Applied
        );
        assert_eq!(
            store.apply("session-b", &push_b, None, NOW),
            ApplyOutcome::Applied
        );

        assert_eq!(store.latest("session-a").map(|e| e.node_count), Some(3));
        assert_eq!(store.latest("session-b").map(|e| e.node_count), Some(9));
        assert_ne!(
            store.digest("session-a", NOW),
            store.digest("session-b", NOW)
        );
        assert_eq!(store.session_count(), 2);

        // 丢掉 A，B 不受影响；A 回到「未连接」。
        assert!(store.forget_session("session-a"));
        assert_eq!(store.latest("session-a"), None);
        assert_eq!(store.digest("session-a", NOW), NOT_CONNECTED_DIGEST);
        assert_eq!(store.latest("session-b").map(|e| e.node_count), Some(9));
        assert_eq!(store.session_count(), 1);
    }

    #[test]
    fn an_unknown_session_reads_as_not_connected() {
        let store = CanvasStateStore::new();
        let summary = store.summary("nobody", NOW);
        assert!(!summary.connected);
        assert_eq!(summary.node_count, 0);
        assert_eq!(summary.selection_count, 0);
        assert!(!summary.has_selection_image);
        assert_eq!(summary.digest, NOT_CONNECTED_DIGEST);
        assert!(summary.digest.contains("not connected"));
    }

    // ── 摘要：只给聚合数字 ──

    #[test]
    fn the_tool_summary_carries_aggregates_but_no_raw_coordinates() {
        let mut value = base_push();
        // 特意给一组「一眼能认出」的坐标，用来证明摘要里没有它们。
        value["nodes"][2]["x"] = json!(987_654.25);
        value["nodes"][2]["y"] = json!(-123_456.5);
        value["nodes"][2]["z"] = json!(7);
        let push = parse_push(&value, NOW).expect("推送合法");

        let mut store = CanvasStateStore::new();
        store.apply("session-a", &push, None, NOW);
        let summary = store.summary("session-a", NOW);

        assert!(summary.connected);
        assert_eq!(summary.node_count, 3);
        assert_eq!(summary.selection_count, 1);
        assert!(!summary.has_selection_image);

        // 摘要文本里不该出现任何坐标值。
        for needle in ["987654.25", "-123456.5"] {
            assert!(
                !summary.digest.contains(needle),
                "摘要里不该出现坐标 {needle}：\n{}",
                summary.digest
            );
        }

        // 工具返回值的键集合必须与 canvas-tools.ts 的输出 schema 一模一样
        // （那边 additionalProperties:false，多一个键客户端会拒）。
        let json = summary.to_json();
        let object = json.as_object().expect("对象");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["connected", "digest", "hasSelectionImage", "nodeCount", "selectionCount"]
        );
        assert_eq!(object["nodeCount"], json!(3));
        assert_eq!(object["selectionCount"], json!(1));
    }

    #[test]
    fn the_digest_collapses_long_inventories_and_selections() {
        let mut value = base_push();
        // 30 个节点（20 个 other + 10 个 image），但画布上其实有 40 个。
        let mut nodes: Vec<Value> = (0..20).map(|_| json!({ "kind": "other" })).collect();
        nodes.extend((0..10).map(|_| json!({ "kind": "image", "name": "n.png" })));
        value["nodes"] = Value::Array(nodes);
        value["nodeCount"] = json!(40);
        // 选了 20 个，但身份列表只带得动 16 个。
        let items: Vec<Value> = (0..MAX_SELECTION_ITEMS)
            .map(|index| json!({ "kind": "image", "name": format!("s{index}.png") }))
            .collect();
        value["selection"] = json!({ "count": 20, "kinds": ["image"], "items": items });
        let push = parse_push(&value, NOW).expect("推送合法");

        let mut mirror = CanvasMirror::new();
        mirror.apply(&push, None, NOW);
        let digest = mirror.digest(NOW);

        // 复数加 s 是实现的规则（1 image / 3 images、1 other / 20 others），
        // 断言原来写成 "20 other" —— 那是断言写错了，不是实现错了。
        // 摘要里 "20 other" 读起来像形容词缺了名词，而 "20 others" 是自然英语。
        assert!(digest.contains("40 shapes (20 others, 10 images)"), "{digest}");
        assert!(digest.contains("- ... 6 more shapes omitted"), "{digest}");
        assert!(digest.contains("- (10 further shapes not itemized)"), "{digest}");
        assert!(digest.contains("Selection: 20 shapes (image)."), "{digest}");
        assert!(digest.contains("- ... 4 more selected shapes omitted"), "{digest}");
        assert!(
            digest.contains("- (4 further selected shapes not itemized)"),
            "{digest}"
        );
    }

    #[test]
    fn the_empty_selection_line_tells_the_model_what_to_ask_for() {
        let mut value = base_push();
        value["selection"] = json!({ "count": 0, "kinds": [] });
        let push = parse_push(&value, NOW).expect("推送合法");
        let mut mirror = CanvasMirror::new();
        mirror.apply(&push, None, NOW);
        let digest = mirror.digest(NOW);
        assert!(
            digest.contains("Selection: none. Ask the user to select shapes"),
            "{digest}"
        );
    }

    #[test]
    fn a_failed_selection_sync_is_reported_with_an_explicit_instruction() {
        let mut value = base_push();
        value["selectionStatus"] = json!("error");
        value["selectionError"] = json!("too-many-selected-shapes");
        let push = parse_push(&value, NOW).expect("推送合法");
        let mut mirror = CanvasMirror::new();
        mirror.apply(&push, None, NOW);
        let digest = mirror.digest(NOW);
        assert!(
            digest.contains("Selection synchronization failed: too-many-selected-shapes"),
            "{digest}"
        );
        // 模型不许自己编「只有图所以看不见」这种解释 —— 摘要里直接禁止。
        assert!(
            digest.contains("Do not claim that image-only selections are invisible"),
            "{digest}"
        );
    }

    #[test]
    fn the_kind_table_and_the_parser_cannot_drift() {
        assert_eq!(CANVAS_NODE_KINDS.len(), 8);
        for text in CANVAS_NODE_KINDS {
            let kind = CanvasNodeKind::parse(text).unwrap_or_else(|| panic!("解析不了 {text}"));
            assert_eq!(kind.as_str(), *text);
        }
        assert!(CanvasNodeKind::parse("sketch").is_none());
    }

    #[test]
    fn age_text_uses_the_three_buckets_from_the_source() {
        assert_eq!(age_text(NOW, NOW), "just now");
        assert_eq!(age_text(NOW + 4_000, NOW), "just now");
        assert_eq!(age_text(NOW + 30_000, NOW), "30s ago");
        assert_eq!(age_text(NOW + 120_000, NOW), "2min ago");
        // 时钟倒退（客户端比宿主快，但没被 5 分钟门槛挡住）时不该出现负数。
        assert_eq!(age_text(NOW - 3_000, NOW), "just now");
    }
}
