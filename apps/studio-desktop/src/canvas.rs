//! 原生无限设计板 & 分镜故事板引擎（Canva 式设计画布）。
//!
//! 本模块既是「可画（Canva）」风格无限设计板的数据模型、交互与光栅导出引擎，
//! 也是桌面端与 Core / MCP Agent 进行双向共创同步的唯一源头：
//!
//! 1. **视口只做一次变换**。世界坐标 ↔ 屏幕坐标只在 `Viewport::to_screen` / `to_world` 发生。
//! 2. **缩放以光标为锚点**。放大缩小时光标下的世界坐标严格不变。
//! 3. **命中测试与磁吸基于世界坐标**，缩放手柄命中半径按屏幕像素恒定。
//! 4. **100% 向后兼容既有 `CanvasItem` / `CanvasKind` / `draw_canvas` / `push_payload` 签名**，
//!    并在此之上提供完整的 Canva 6 类设计节点、8 向缩放、智能磁吸、多选框选、
//!    40 步 Undo/Redo、4 套设计模板、分镜序列提取、MCP 双向热同步与纯 Rust PNG 光栅导出。

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2,
    vec2,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

// ─────────────────────────────── 常量 ───────────────────────────────

pub const MIN_ZOOM: f32 = 0.15;
pub const MAX_ZOOM: f32 = 4.0;
/// 节点缩放最小宽高保护（世界坐标单位）。
pub const MIN_NODE_SIZE: f32 = 24.0;
/// 智能磁吸默认吸附阈值（世界坐标单位，8px）。
pub const SNAP_THRESHOLD_WORLD: f32 = 8.0;
/// 撤销 / 重做历史栈上限。
pub const MAX_UNDO_STEPS: usize = 40;
/// 与 Core `canvas_state::MAX_NODES` 对齐的单次推送节点数组上限。
const CORE_MAX_NODES: usize = 48;
/// 与 Core `canvas_state::MAX_SELECTION_ITEMS` 对齐的选区预览上限。
const CORE_MAX_SELECTION_ITEMS: usize = 16;
/// 与 Core `canvas_state::MAX_SELECTION_KINDS` 对齐的选区种类上限。
const CORE_MAX_SELECTION_KINDS: usize = 8;
/// PNG 光栅导出单边安全上限，防止超大世界包围盒耗尽内存。
const MAX_EXPORT_EDGE: u32 = 4096;

// ─────────────────────────────── 时间工具（纯 std，零外部依赖） ───────────────────────────────

/// 当前 UTC 毫秒时间戳（`studio_core::canvas_state::parse_push` 的 `updatedAt` 必填格式）。
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// 把 Unix 秒数格式化为标准 RFC3339 UTC 字符串 `YYYY-MM-DDTHH:MM:SSZ`（纯整数运算，无 `chrono` 依赖）。
pub fn format_rfc3339_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant `civil_from_days`：精确覆盖公历全部闰年规则。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// 当前 UTC 时间的标准 RFC3339 字符串 `YYYY-MM-DDTHH:MM:SSZ`。
pub fn now_rfc3339_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_rfc3339_utc(secs)
}

// ─────────────────────────────── 视口 ───────────────────────────────

/// 画布视口：世界坐标与屏幕坐标之间的一层。
#[derive(Clone, Debug)]
pub struct Viewport {
    /// 世界坐标里，屏幕左上角对应哪一点。
    pub offset: Vec2,
    /// 缩放倍数。1.0 = 原始大小。
    pub zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { offset: Vec2::ZERO, zoom: 1.0 }
    }
}

impl Viewport {
    /// 世界坐标 → 屏幕坐标。
    pub fn to_screen(&self, screen_origin: Pos2, world: Vec2) -> Pos2 {
        screen_origin + (world - self.offset) * self.zoom
    }

    /// 屏幕坐标 → 世界坐标。命中测试与拖拽都用它。
    pub fn to_world(&self, screen_origin: Pos2, screen: Pos2) -> Vec2 {
        (screen - screen_origin) / self.zoom + self.offset
    }

    /// 以某个屏幕点为锚点缩放：缩放前后，该点下面的世界坐标保持不变。
    pub fn zoom_at(&mut self, screen_origin: Pos2, anchor: Pos2, factor: f32) {
        let before = self.to_world(screen_origin, anchor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let after = self.to_world(screen_origin, anchor);
        // 把视口挪回去，让 before 重新落回 anchor 之下。
        self.offset += before - after;
    }

    /// 把全部节点框进视野（「适应内容」）。
    pub fn fit(&mut self, screen: Rect, content: Option<Rect>) {
        let Some(content) = content else {
            self.offset = Vec2::ZERO;
            self.zoom = 1.0;
            return;
        };
        let margin = 48.0;
        let avail = Vec2::new(
            (screen.width() - margin * 2.0).max(1.0),
            (screen.height() - margin * 2.0).max(1.0),
        );
        let size = content.size();
        let zoom = (avail.x / size.x.max(1.0))
            .min(avail.y / size.y.max(1.0))
            .clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = zoom;
        // 让内容中心对齐屏幕中心。
        let center = content.center().to_vec2();
        self.offset = center - screen.size() / 2.0 / zoom;
    }
}

// ─────────────────────────────── Canva 全要素设计模型 ───────────────────────────────

/// 画布上的一个基础节点（保留全部既有公开字段，与 `app.rs` 100% 兼容）。
///
/// ★ 坐标存 f32 而不是整数：拖拽是连续的，取整会让拖动一格一格跳。
#[derive(Clone)]
pub struct CanvasItem {
    pub id: String,
    pub kind: CanvasKind,
    /// 世界坐标里的左上角。
    pub pos: Vec2,
    pub size: Vec2,
    /// z 序；大的在上。
    pub z: i64,
    /// 图片节点的纹理（来自画廊或生成结果）。
    pub texture: Option<egui::TextureHandle>,
    /// 图片节点对应的画廊 asset id（推给 Core 时要用）。
    pub gallery_id: Option<String>,
    /// 文本预览（文字/便签节点，或图片节点的提示词/画板标题）。
    pub label: String,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasKind {
    Image,
    Text,
    Note,
    Draw,
    Frame,
    Other,
    /// 矢量几何与琉璃卡片形状。
    Shape,
    /// 矢量装饰贴纸。
    Sticker,
}

impl CanvasKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Text => "text",
            Self::Note => "note",
            Self::Draw => "draw",
            Self::Frame => "frame",
            Self::Shape => "geo",
            Self::Sticker => "other",
            Self::Other => "other",
        }
    }

    /// 映射到 Core `studio_core::canvas_state::CANVAS_NODE_KINDS` 认可的 8 种类型。
    pub fn core_kind(self, element: Option<&DesignElement>) -> &'static str {
        match element {
            Some(DesignElement::Image { .. }) => "image",
            Some(DesignElement::Text { .. }) => "text",
            Some(DesignElement::Note { .. }) => "note",
            Some(DesignElement::Frame { .. }) => "frame",
            Some(DesignElement::Shape { .. }) => "geo",
            Some(DesignElement::Sticker { kind: StickerKind::ArrowRight, .. }) => "arrow",
            Some(DesignElement::Sticker { .. }) => "other",
            None => self.as_str(),
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "image" => Self::Image,
            "text" => Self::Text,
            "note" => Self::Note,
            "draw" => Self::Draw,
            "frame" => Self::Frame,
            "geo" | "shape" => Self::Shape,
            "sticker" | "arrow" => Self::Sticker,
            _ => Self::Other,
        }
    }
}

impl std::fmt::Debug for CanvasItem {
    // TextureHandle 没有实现 Debug，而这里只需要「有没有纹理」这一条信息。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanvasItem")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("pos", &self.pos)
            .field("size", &self.size)
            .field("z", &self.z)
            .field("has_texture", &self.texture.is_some())
            .field("gallery_id", &self.gallery_id)
            .field("selected", &self.selected)
            .finish()
    }
}

impl CanvasItem {
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.pos.to_pos2(), self.size)
    }
}

/// 矢量形状种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DesignShape {
    #[default]
    Rect,
    Circle,
    Pill,
    GlassCard,
    Divider,
}

impl DesignShape {
    pub const ALL: [Self; 5] = [
        Self::Rect,
        Self::Circle,
        Self::Pill,
        Self::GlassCard,
        Self::Divider,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rect => "rect",
            Self::Circle => "circle",
            Self::Pill => "pill",
            Self::GlassCard => "glass_card",
            Self::Divider => "divider",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "circle" | "ellipse" | "oval" => Self::Circle,
            "pill" | "capsule" => Self::Pill,
            "glass_card" | "glasscard" | "glass" => Self::GlassCard,
            "divider" | "line" => Self::Divider,
            _ => Self::Rect,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Rect => "圆角矩形",
            Self::Circle => "圆形光斑",
            Self::Pill => "胶囊标签",
            Self::GlassCard => "琉璃卡片",
            Self::Divider => "分割线",
        }
    }
}

/// 海报画板 / 视频分镜镜号框预设尺寸。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FramePreset {
    #[default]
    Widescreen16x9,
    Portrait9x16,
    Cover3x4,
    Square1x1,
}

impl FramePreset {
    pub const ALL: [Self; 4] = [
        Self::Widescreen16x9,
        Self::Portrait9x16,
        Self::Cover3x4,
        Self::Square1x1,
    ];

    pub fn size(self) -> Vec2 {
        let (w, h) = self.pixel_size();
        vec2(w as f32, h as f32)
    }

    pub fn pixel_size(self) -> (u32, u32) {
        match self {
            Self::Widescreen16x9 => (1280, 720),
            Self::Portrait9x16 => (720, 1280),
            Self::Cover3x4 => (900, 1200),
            Self::Square1x1 => (1024, 1024),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Widescreen16x9 => "16:9",
            Self::Portrait9x16 => "9:16",
            Self::Cover3x4 => "3:4",
            Self::Square1x1 => "1:1",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "9:16" | "portrait9x16" | "portrait" => Self::Portrait9x16,
            "3:4" | "cover3x4" | "poster" => Self::Cover3x4,
            "1:1" | "square1x1" | "square" => Self::Square1x1,
            _ => Self::Widescreen16x9,
        }
    }

    pub fn infer_from_size(size: Vec2) -> Self {
        let w = size.x.max(1.0);
        let h = size.y.max(1.0);
        let ratio = w / h;
        if ratio > 1.35 {
            Self::Widescreen16x9
        } else if ratio < 0.65 {
            Self::Portrait9x16
        } else if ratio < 0.88 {
            Self::Cover3x4
        } else {
            Self::Square1x1
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Widescreen16x9 => "16:9 宽屏分镜 (1280×720)",
            Self::Portrait9x16 => "9:16 竖屏封面 (720×1280)",
            Self::Cover3x4 => "3:4 海报画板 (900×1200)",
            Self::Square1x1 => "1:1 方图画板 (1024×1024)",
        }
    }
}

/// 矢量装饰贴纸种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StickerKind {
    #[default]
    Sparkle4,
    CrescentMoon,
    Butterfly,
    FilmBadge,
    ArrowRight,
}

impl StickerKind {
    pub const ALL: [Self; 5] = [
        Self::Sparkle4,
        Self::CrescentMoon,
        Self::Butterfly,
        Self::FilmBadge,
        Self::ArrowRight,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sparkle4 => "sparkle4",
            Self::CrescentMoon => "crescent_moon",
            Self::Butterfly => "butterfly",
            Self::FilmBadge => "film_badge",
            Self::ArrowRight => "arrow_right",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "crescent_moon" | "crescentmoon" | "moon" => Self::CrescentMoon,
            "butterfly" => Self::Butterfly,
            "film_badge" | "filmbadge" | "film" => Self::FilmBadge,
            "arrow_right" | "arrowright" | "arrow" => Self::ArrowRight,
            _ => Self::Sparkle4,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Sparkle4 => "四芒星芒",
            Self::CrescentMoon => "新月弯钩",
            Self::Butterfly => "月光折纸蝶",
            Self::FilmBadge => "胶片镜号徽章",
            Self::ArrowRight => "分镜流向箭头",
        }
    }
}

fn default_font_size() -> f32 {
    24.0
}
fn default_text_color() -> [u8; 4] {
    [244, 242, 255, 255]
}
fn default_shape_fill() -> [u8; 4] {
    [40, 44, 88, 170]
}
fn default_shape_stroke() -> [u8; 4] {
    [214, 210, 255, 110]
}
fn default_stroke_width() -> f32 {
    1.5
}
fn default_corner_radius() -> f32 {
    14.0
}
fn default_frame_bg() -> [u8; 4] {
    [18, 20, 48, 255]
}
fn default_sticker_tint() -> [u8; 4] {
    [185, 168, 255, 240]
}
fn default_note_color() -> [u8; 4] {
    [52, 46, 86, 235]
}
fn default_opacity() -> f32 {
    1.0
}
fn default_visible() -> bool {
    true
}

/// 6 类可画（Canva）全要素设计元素数据载荷。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "elementKind", rename_all = "camelCase")]
pub enum DesignElement {
    Image {
        #[serde(default)]
        job_id: String,
        #[serde(default)]
        asset_id: String,
    },
    Text {
        #[serde(default)]
        content: String,
        #[serde(default = "default_font_size")]
        font_size: f32,
        #[serde(default = "default_text_color")]
        color: [u8; 4],
        #[serde(default)]
        align_center: bool,
        #[serde(default)]
        bold: bool,
    },
    Shape {
        #[serde(default)]
        shape: DesignShape,
        #[serde(default = "default_shape_fill")]
        fill: [u8; 4],
        #[serde(default = "default_shape_stroke")]
        stroke: [u8; 4],
        #[serde(default = "default_stroke_width")]
        stroke_width: f32,
        #[serde(default = "default_corner_radius")]
        corner_radius: f32,
    },
    Frame {
        #[serde(default)]
        label: String,
        #[serde(default)]
        preset: FramePreset,
        #[serde(default = "default_frame_bg")]
        bg: [u8; 4],
    },
    Sticker {
        #[serde(default)]
        kind: StickerKind,
        #[serde(default = "default_sticker_tint")]
        tint: [u8; 4],
    },
    Note {
        #[serde(default)]
        text: String,
        #[serde(default = "default_note_color")]
        color: [u8; 4],
    },
}

impl DesignElement {
    pub fn canvas_kind(&self) -> CanvasKind {
        match self {
            Self::Image { .. } => CanvasKind::Image,
            Self::Text { .. } => CanvasKind::Text,
            Self::Shape { .. } => CanvasKind::Shape,
            Self::Frame { .. } => CanvasKind::Frame,
            Self::Sticker { .. } => CanvasKind::Sticker,
            Self::Note { .. } => CanvasKind::Note,
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Image { asset_id, .. } => {
                if asset_id.is_empty() {
                    "图片占位".to_owned()
                } else {
                    asset_id.clone()
                }
            }
            Self::Text { content, .. } => content.clone(),
            Self::Shape { shape, .. } => shape.label_zh().to_owned(),
            Self::Frame { label, preset, .. } => {
                if label.is_empty() {
                    preset.label_zh().to_owned()
                } else {
                    label.clone()
                }
            }
            Self::Sticker { kind, .. } => kind.label_zh().to_owned(),
            Self::Note { text, .. } => text.clone(),
        }
    }

    pub fn gallery_ref(&self) -> Option<String> {
        match self {
            Self::Image { job_id, asset_id } => {
                if asset_id.is_empty() {
                    None
                } else if job_id.is_empty() {
                    Some(asset_id.clone())
                } else {
                    Some(format!("{job_id}:{asset_id}"))
                }
            }
            _ => None,
        }
    }
}

/// 节点的 Canva 富设计元数据（挂在 `CanvasDoc` 中按 `id` 索引，兼容旧 `CanvasItem`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeMeta {
    pub element: DesignElement,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default = "default_corner_radius")]
    pub corner_radius: f32,
    #[serde(default)]
    pub locked: bool,
    #[serde(default = "default_visible")]
    pub visible: bool,
}

impl NodeMeta {
    pub fn from_element(element: DesignElement) -> Self {
        let corner_radius = match &element {
            DesignElement::Shape { corner_radius, .. } => *corner_radius,
            DesignElement::Image { .. } => 10.0,
            DesignElement::Frame { .. } => 6.0,
            DesignElement::Note { .. } => 10.0,
            _ => 8.0,
        };
        Self {
            element,
            opacity: 1.0,
            corner_radius,
            locked: false,
            visible: true,
        }
    }

    /// 对通过旧 `CanvasItem` 直接构造的节点推导出默认富元数据。
    pub fn infer_from_item(item: &CanvasItem) -> Self {
        let element = match item.kind {
            CanvasKind::Image => {
                let (job_id, asset_id) = split_gallery_ref(item.gallery_id.as_deref());
                DesignElement::Image { job_id, asset_id }
            }
            CanvasKind::Text => DesignElement::Text {
                content: item.label.clone(),
                font_size: 24.0,
                color: default_text_color(),
                align_center: false,
                bold: false,
            },
            CanvasKind::Note => DesignElement::Note {
                text: item.label.clone(),
                color: default_note_color(),
            },
            CanvasKind::Frame => DesignElement::Frame {
                label: item.label.clone(),
                preset: FramePreset::infer_from_size(item.size),
                bg: default_frame_bg(),
            },
            CanvasKind::Shape => DesignElement::Shape {
                shape: DesignShape::Rect,
                fill: default_shape_fill(),
                stroke: default_shape_stroke(),
                stroke_width: default_stroke_width(),
                corner_radius: default_corner_radius(),
            },
            CanvasKind::Sticker => DesignElement::Sticker {
                kind: StickerKind::Sparkle4,
                tint: default_sticker_tint(),
            },
            CanvasKind::Draw | CanvasKind::Other => DesignElement::Shape {
                shape: DesignShape::Rect,
                fill: [34, 38, 56, 210],
                stroke: [190, 196, 224, 70],
                stroke_width: 1.0,
                corner_radius: 8.0,
            },
        };
        Self::from_element(element)
    }
}

/// 完整 Canva 设计节点视图 / 构造器（供 `design_board.rs` 与新业务层直接使用）。
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasNode {
    pub id: String,
    pub element: DesignElement,
    pub pos: Vec2,
    pub size: Vec2,
    pub z: i64,
    pub opacity: f32,
    pub corner_radius: f32,
    pub locked: bool,
    pub visible: bool,
    pub selected: bool,
    pub label: String,
}

impl CanvasNode {
    pub fn new(id: impl Into<String>, element: DesignElement, pos: Vec2, size: Vec2) -> Self {
        let label = element.display_label();
        let meta = NodeMeta::from_element(element);
        Self {
            id: id.into(),
            element: meta.element,
            pos,
            size: vec2(size.x.max(MIN_NODE_SIZE), size.y.max(MIN_NODE_SIZE)),
            z: 0,
            opacity: meta.opacity,
            corner_radius: meta.corner_radius,
            locked: meta.locked,
            visible: meta.visible,
            selected: false,
            label,
        }
    }

    pub fn image(
        id: impl Into<String>,
        job_id: impl Into<String>,
        asset_id: impl Into<String>,
        pos: Vec2,
        size: Vec2,
    ) -> Self {
        Self::new(
            id,
            DesignElement::Image { job_id: job_id.into(), asset_id: asset_id.into() },
            pos,
            size,
        )
    }

    pub fn text(
        id: impl Into<String>,
        content: impl Into<String>,
        font_size: f32,
        color: [u8; 4],
        pos: Vec2,
        size: Vec2,
    ) -> Self {
        Self::new(
            id,
            DesignElement::Text {
                content: content.into(),
                font_size,
                color,
                align_center: false,
                bold: false,
            },
            pos,
            size,
        )
    }

    pub fn shape(
        id: impl Into<String>,
        shape: DesignShape,
        fill: [u8; 4],
        stroke: [u8; 4],
        pos: Vec2,
        size: Vec2,
    ) -> Self {
        let corner_radius = match shape {
            DesignShape::Pill => size.x.min(size.y) * 0.5,
            DesignShape::GlassCard => 20.0,
            DesignShape::Divider => 2.0,
            _ => 12.0,
        };
        Self::new(
            id,
            DesignElement::Shape {
                shape,
                fill,
                stroke,
                stroke_width: 1.5,
                corner_radius,
            },
            pos,
            size,
        )
    }

    pub fn frame(
        id: impl Into<String>,
        label: impl Into<String>,
        preset: FramePreset,
        bg: [u8; 4],
        pos: Vec2,
    ) -> Self {
        Self::new(
            id,
            DesignElement::Frame { label: label.into(), preset, bg },
            pos,
            preset.size(),
        )
    }

    pub fn sticker(
        id: impl Into<String>,
        kind: StickerKind,
        tint: [u8; 4],
        pos: Vec2,
        size: Vec2,
    ) -> Self {
        Self::new(id, DesignElement::Sticker { kind, tint }, pos, size)
    }

    pub fn note(
        id: impl Into<String>,
        text: impl Into<String>,
        color: [u8; 4],
        pos: Vec2,
        size: Vec2,
    ) -> Self {
        Self::new(id, DesignElement::Note { text: text.into(), color }, pos, size)
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius.max(0.0);
        if let DesignElement::Shape { corner_radius, .. } = &mut self.element {
            *corner_radius = self.corner_radius;
        }
        self
    }

    pub fn with_locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }

    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn with_text_style(mut self, align_center: bool, bold: bool) -> Self {
        if let DesignElement::Text { align_center: ac, bold: b, .. } = &mut self.element {
            *ac = align_center;
            *b = bold;
        }
        self
    }

    pub fn with_stroke_width(mut self, width: f32) -> Self {
        if let DesignElement::Shape { stroke_width, .. } = &mut self.element {
            *stroke_width = width.max(0.0);
        }
        self
    }

    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.pos.to_pos2(), self.size)
    }
}

// ─────────────────────────────── 缩放柄 / 磁吸 / 模板 ───────────────────────────────

/// 8 方向缩放控制柄。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

impl ResizeHandle {
    pub const ALL: [Self; 8] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
    ];

    /// 返回该控制柄在矩形上的锚点位置（世界或屏幕坐标皆适用）。
    pub fn anchor_pos(self, rect: Rect) -> Pos2 {
        let cx = rect.center().x;
        let cy = rect.center().y;
        match self {
            Self::NW => pos2(rect.left(), rect.top()),
            Self::N => pos2(cx, rect.top()),
            Self::NE => pos2(rect.right(), rect.top()),
            Self::E => pos2(rect.right(), cy),
            Self::SE => pos2(rect.right(), rect.bottom()),
            Self::S => pos2(cx, rect.bottom()),
            Self::SW => pos2(rect.left(), rect.bottom()),
            Self::W => pos2(rect.left(), cy),
        }
    }

    pub fn cursor(self) -> CursorIcon {
        match self {
            Self::NW | Self::SE => CursorIcon::ResizeNwSe,
            Self::NE | Self::SW => CursorIcon::ResizeNeSw,
            Self::N | Self::S => CursorIcon::ResizeVertical,
            Self::E | Self::W => CursorIcon::ResizeHorizontal,
        }
    }
}

/// 智能磁吸参考线方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAxis {
    /// 垂直线（对齐左/中/右，coord 为世界 X）。
    Vertical,
    /// 水平线（对齐顶/中/底，coord 为世界 Y）。
    Horizontal,
}

/// 智能磁吸对齐辅助线（世界坐标）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapGuide {
    pub axis: SnapAxis,
    pub coord: f32,
    pub span_start: f32,
    pub span_end: f32,
}

/// 4 套内置一键海报 / 分镜设计模板。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DesignTemplate {
    /// 月光封面海报（3:4 · 900×1200）
    MoonlightPoster,
    /// 电影四格分镜（4× 16:9 · 1280×720）
    CinemaStoryboard4,
    /// 琉璃产品宣传卡（1:1 · 1024×1024）
    GlassPromoCard,
    /// 9:16 竖屏封面（720×1280）
    ShortVideoCover,
}

impl DesignTemplate {
    pub const ALL: [Self; 4] = [
        Self::MoonlightPoster,
        Self::CinemaStoryboard4,
        Self::GlassPromoCard,
        Self::ShortVideoCover,
    ];

    pub fn title_zh(self) -> &'static str {
        match self {
            Self::MoonlightPoster => "月光封面海报",
            Self::CinemaStoryboard4 => "电影四格分镜",
            Self::GlassPromoCard => "琉璃产品宣传卡",
            Self::ShortVideoCover => "9:16 竖屏封面",
        }
    }

    pub fn subtitle_zh(self) -> &'static str {
        match self {
            Self::MoonlightPoster => "3:4 画册海报 · 主视觉 + 琉璃文案卡 + 月光贴纸",
            Self::CinemaStoryboard4 => "4×16:9 宽屏分镜板 · 自动镜号与脚本便签",
            Self::GlassPromoCard => "1:1 磨砂玻璃宣传卡 · 左右双栏商品构图",
            Self::ShortVideoCover => "9:16 短视频竖屏封面 · 高亮胶囊标签 + 大字幕",
        }
    }

    pub fn preset(self) -> FramePreset {
        match self {
            Self::MoonlightPoster => FramePreset::Cover3x4,
            Self::CinemaStoryboard4 => FramePreset::Widescreen16x9,
            Self::GlassPromoCard => FramePreset::Square1x1,
            Self::ShortVideoCover => FramePreset::Portrait9x16,
        }
    }
}

// ─────────────────────────────── 文档与撤销栈 ───────────────────────────────

#[derive(Clone, Debug)]
struct CanvasSnapshot {
    items: Vec<CanvasItem>,
    meta: HashMap<String, NodeMeta>,
    selected_ids: Vec<String>,
    next_z: i64,
}

#[derive(Clone, Debug, Default)]
enum BoardInteraction {
    #[default]
    Idle,
    Panning,
    Marquee {
        start_world: Vec2,
        current_world: Vec2,
        additive: bool,
    },
    DraggingNodes {
        start_pointer_world: Vec2,
        initial_positions: Vec<(String, Vec2)>,
        undo_pushed: bool,
    },
    ResizingNode {
        node_id: String,
        handle: ResizeHandle,
        start_pointer_world: Vec2,
        initial_rect: Rect,
        undo_pushed: bool,
    },
}

/// 一整块设计板文档。
#[derive(Clone, Debug, Default)]
pub struct CanvasDoc {
    /// 节点列表（保持公开与旧版完全一致，供 `app.rs` 直接读取）。
    pub items: Vec<CanvasItem>,
    /// 每个节点的 Canva 富设计元数据（按 `item.id` 索引）。
    meta: HashMap<String, NodeMeta>,
    /// 当前多选节点 ID 列表（有序，与 `item.selected` 自动同步）。
    pub selected_ids: Vec<String>,
    /// 当前激活的智能磁吸对齐辅助线（世界坐标）。
    pub active_guides: Vec<SnapGuide>,
    /// 递增的 z 计数，保证新拖进来的永远在最上面。
    next_z: i64,
    /// 撤销栈（最多 `MAX_UNDO_STEPS = 40` 步）。
    undo_stack: Vec<CanvasSnapshot>,
    /// 重做栈（最多 `MAX_UNDO_STEPS = 40` 步）。
    redo_stack: Vec<CanvasSnapshot>,
    /// 跨帧拖拽/缩放/框选交互状态机。
    interaction: BoardInteraction,
}

impl CanvasDoc {
    /// 向画布添加一个基础节点（兼容旧 API），自动分配最顶层 z 序与默认富元数据。
    pub fn add(&mut self, mut item: CanvasItem) -> String {
        self.next_z += 1;
        item.z = self.next_z;
        let id = item.id.clone();
        let meta = NodeMeta::infer_from_item(&item);
        self.meta.entry(id.clone()).or_insert(meta);
        if item.selected && !self.selected_ids.iter().any(|s| s == &id) {
            self.selected_ids.push(id.clone());
        }
        self.items.push(item);
        id
    }

    /// 向画布添加一个完整 Canva 设计节点（记录 Undo 快照）。
    pub fn add_node(&mut self, node: CanvasNode) -> String {
        self.push_undo();
        self.add_node_raw(node)
    }

    fn add_node_raw(&mut self, node: CanvasNode) -> String {
        self.next_z += 1;
        let z = if node.z != 0 {
            self.next_z = self.next_z.max(node.z);
            node.z
        } else {
            self.next_z
        };
        let id = node.id.clone();
        let kind = node.element.canvas_kind();
        let gallery_id = node.element.gallery_ref();
        let label = if node.label.is_empty() {
            node.element.display_label()
        } else {
            node.label
        };
        let meta = NodeMeta {
            element: node.element,
            opacity: node.opacity.clamp(0.0, 1.0),
            corner_radius: node.corner_radius.max(0.0),
            locked: node.locked,
            visible: node.visible,
        };
        let item = CanvasItem {
            id: id.clone(),
            kind,
            pos: node.pos,
            size: vec2(node.size.x.max(MIN_NODE_SIZE), node.size.y.max(MIN_NODE_SIZE)),
            z,
            texture: None,
            gallery_id,
            label,
            selected: node.selected,
        };
        self.meta.insert(id.clone(), meta);
        if item.selected && !self.selected_ids.iter().any(|s| s == &id) {
            self.selected_ids.push(id.clone());
        }
        self.items.push(item);
        id
    }

    /// 取某个 `CanvasItem` 对应的富元数据；若外部直接 push 了裸 `CanvasItem`，按其字段安全推导。
    pub fn meta_for(&self, item: &CanvasItem) -> NodeMeta {
        self.meta
            .get(&item.id)
            .cloned()
            .unwrap_or_else(|| NodeMeta::infer_from_item(item))
    }

    /// 按 id 取完整 `CanvasNode` 视图。
    pub fn get_node(&self, id: &str) -> Option<CanvasNode> {
        let item = self.items.iter().find(|i| i.id == id)?;
        let meta = self.meta_for(item);
        Some(CanvasNode {
            id: item.id.clone(),
            element: meta.element,
            pos: item.pos,
            size: item.size,
            z: item.z,
            opacity: meta.opacity,
            corner_radius: meta.corner_radius,
            locked: meta.locked,
            visible: meta.visible,
            selected: item.selected,
            label: item.label.clone(),
        })
    }

    /// 按 z 升序返回全部 `CanvasNode`。
    pub fn nodes(&self) -> Vec<CanvasNode> {
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| self.items[i].z);
        order
            .into_iter()
            .filter_map(|i| self.get_node(&self.items[i].id))
            .collect()
    }

    /// 原地更新指定节点的全部 Canva 属性，自动记录 Undo 快照并同步 `CanvasItem` 摘要字段。
    pub fn update_node(&mut self, id: &str, edit: impl FnOnce(&mut CanvasNode)) -> bool {
        self.update_node_inner(id, true, edit)
    }

    /// 原地更新指定节点但不压入 Undo（供属性检视器滑块/输入框连续交互配合起始 `push_undo()` 使用）。
    pub fn update_node_without_undo(&mut self, id: &str, edit: impl FnOnce(&mut CanvasNode)) -> bool {
        self.update_node_inner(id, false, edit)
    }

    fn update_node_inner(
        &mut self,
        id: &str,
        record_undo: bool,
        edit: impl FnOnce(&mut CanvasNode),
    ) -> bool {
        let Some(mut node) = self.get_node(id) else {
            return false;
        };
        let before = node.clone();
        edit(&mut node);
        node.opacity = node.opacity.clamp(0.0, 1.0);
        node.corner_radius = node.corner_radius.max(0.0);
        node.size = vec2(node.size.x.max(MIN_NODE_SIZE), node.size.y.max(MIN_NODE_SIZE));
        if node == before {
            return false;
        }
        if record_undo {
            self.push_undo();
        }
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.kind = node.element.canvas_kind();
            item.pos = node.pos;
            item.size = node.size;
            item.z = node.z;
            item.gallery_id = node.element.gallery_ref().or_else(|| item.gallery_id.clone());
            item.label = match &node.element {
                DesignElement::Text { content, .. } => content.clone(),
                DesignElement::Note { text, .. } => text.clone(),
                DesignElement::Frame { label, .. } => label.clone(),
                _ => node.label.clone(),
            };
            item.selected = node.selected;
        }
        self.meta.insert(
            id.to_owned(),
            NodeMeta {
                element: node.element,
                opacity: node.opacity,
                corner_radius: node.corner_radius,
                locked: node.locked,
                visible: node.visible,
            },
        );
        self.sync_selected_ids_from_items();
        true
    }

    pub fn set_opacity(&mut self, id: &str, opacity: f32) -> bool {
        self.update_node(id, |n| n.opacity = opacity.clamp(0.0, 1.0))
    }

    pub fn set_corner_radius(&mut self, id: &str, radius: f32) -> bool {
        self.update_node(id, |n| {
            n.corner_radius = radius.max(0.0);
            if let DesignElement::Shape { corner_radius, .. } = &mut n.element {
                *corner_radius = n.corner_radius;
            }
        })
    }

    pub fn set_locked(&mut self, id: &str, locked: bool) -> bool {
        self.update_node(id, |n| n.locked = locked)
    }

    pub fn set_visible(&mut self, id: &str, visible: bool) -> bool {
        self.update_node(id, |n| n.visible = visible)
    }

    pub fn set_element(&mut self, id: &str, element: DesignElement) -> bool {
        self.update_node(id, |n| {
            n.label = element.display_label();
            n.element = element;
        })
    }

    pub fn is_locked(&self, id: &str) -> bool {
        self.meta.get(id).is_some_and(|m| m.locked)
    }

    pub fn is_visible(&self, id: &str) -> bool {
        self.meta.get(id).map_or(true, |m| m.visible)
    }

    /// 所有可见节点围成的世界坐标包围盒。
    pub fn content_rect(&self) -> Option<Rect> {
        let mut iter = self
            .items
            .iter()
            .filter(|item| self.is_visible(&item.id))
            .map(CanvasItem::rect);
        let first = iter.next()?;
        Some(iter.fold(first, |acc, r| acc.union(r)))
    }

    /// 清空全部节点（可撤销）。
    pub fn clear(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.push_undo();
        self.items.clear();
        self.meta.clear();
        self.selected_ids.clear();
        self.active_guides.clear();
        self.next_z = 0;
    }

    // ── Undo / Redo ──

    fn snapshot(&self) -> CanvasSnapshot {
        // 剥离 GPU 纹理句柄，避免 40 步历史栈长期滞留显存
        let items = self
            .items
            .iter()
            .map(|item| {
                let mut stripped = item.clone();
                stripped.texture = None;
                stripped
            })
            .collect();
        CanvasSnapshot {
            items,
            meta: self.meta.clone(),
            selected_ids: self.selected_ids.clone(),
            next_z: self.next_z,
        }
    }

    fn restore(&mut self, mut snap: CanvasSnapshot) {
        let mut live_by_id: HashMap<String, egui::TextureHandle> = HashMap::new();
        let mut live_by_gid: HashMap<String, egui::TextureHandle> = HashMap::new();
        for item in &self.items {
            if let Some(tex) = &item.texture {
                live_by_id.insert(item.id.clone(), tex.clone());
                if let Some(gid) = &item.gallery_id {
                    live_by_gid.insert(gid.clone(), tex.clone());
                }
            }
        }
        for item in &mut snap.items {
            if item.texture.is_none() {
                if let Some(tex) = live_by_id.get(&item.id) {
                    item.texture = Some(tex.clone());
                } else if let Some(gid) = item.gallery_id.as_deref() {
                    if let Some(tex) = live_by_gid.get(gid) {
                        item.texture = Some(tex.clone());
                    }
                }
            }
        }
        self.items = snap.items;
        self.meta = snap.meta;
        self.selected_ids = snap.selected_ids;
        self.next_z = snap.next_z;
        self.active_guides.clear();
        self.interaction = BoardInteraction::Idle;
    }

    /// 记录一步撤销快照（最多保留 40 步；新操作会清空重做栈）。
    pub fn push_undo(&mut self) {
        let snap = self.snapshot();
        self.undo_stack.push(snap);
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            let overflow = self.undo_stack.len() - MAX_UNDO_STEPS;
            self.undo_stack.drain(0..overflow);
        }
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        if self.redo_stack.len() > MAX_UNDO_STEPS {
            let overflow = self.redo_stack.len() - MAX_UNDO_STEPS;
            self.redo_stack.drain(0..overflow);
        }
        self.restore(prev);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            let overflow = self.undo_stack.len() - MAX_UNDO_STEPS;
            self.undo_stack.drain(0..overflow);
        }
        self.restore(next);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    // ── Z 序与图层管理 ──

    /// 置顶：移至所有图层最上方。
    pub fn bring_to_front(&mut self, id: &str) -> bool {
        let max_z = self.items.iter().map(|i| i.z).max().unwrap_or(0);
        let Some(current_z) = self.items.iter().find(|i| i.id == id).map(|i| i.z) else {
            return false;
        };
        if current_z == max_z && self.items.iter().filter(|i| i.z == max_z).count() == 1 {
            return false;
        }
        self.push_undo();
        self.next_z = self.next_z.max(max_z) + 1;
        let new_z = self.next_z;
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.z = new_z;
            return true;
        }
        false
    }

    /// 置底：移至所有图层最下方。
    pub fn send_to_back(&mut self, id: &str) -> bool {
        let min_z = self.items.iter().map(|i| i.z).min().unwrap_or(0);
        let Some(current_z) = self.items.iter().find(|i| i.id == id).map(|i| i.z) else {
            return false;
        };
        if current_z == min_z && self.items.iter().filter(|i| i.z == min_z).count() == 1 {
            return false;
        }
        self.push_undo();
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.z = min_z - 1;
            return true;
        }
        false
    }

    /// 上移一层：与紧邻的上一个图层交换 z 序。
    pub fn move_layer_up(&mut self, id: &str) -> bool {
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| self.items[i].z);
        let Some(pos) = order.iter().position(|&idx| self.items[idx].id == id) else {
            return false;
        };
        if pos + 1 >= order.len() {
            return false;
        }
        self.push_undo();
        let a = order[pos];
        let b = order[pos + 1];
        if self.items[a].z == self.items[b].z {
            self.items[a].z += 1;
            self.next_z = self.next_z.max(self.items[a].z);
        } else {
            let za = self.items[a].z;
            let zb = self.items[b].z;
            self.items[a].z = zb;
            self.items[b].z = za;
        }
        true
    }

    /// 下移一层：与紧邻的下一个图层交换 z 序。
    pub fn move_layer_down(&mut self, id: &str) -> bool {
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| self.items[i].z);
        let Some(pos) = order.iter().position(|&idx| self.items[idx].id == id) else {
            return false;
        };
        if pos == 0 {
            return false;
        }
        self.push_undo();
        let a = order[pos];
        let b = order[pos - 1];
        if self.items[a].z == self.items[b].z {
            self.items[a].z -= 1;
        } else {
            let za = self.items[a].z;
            let zb = self.items[b].z;
            self.items[a].z = zb;
            self.items[b].z = za;
        }
        true
    }

    /// 复制当前所有选中节点，向右下偏移 `(28, 28)` 并将副本设为新选区。
    pub fn duplicate_selected(&mut self) -> Vec<String> {
        self.sync_selected_ids_from_items();
        let targets: Vec<String> = self.selected_ids.clone();
        if targets.is_empty() {
            return Vec::new();
        }
        self.push_undo();
        let mut clones: Vec<(CanvasItem, NodeMeta)> = Vec::new();
        for id in &targets {
            if let Some(orig) = self.items.iter().find(|i| &i.id == id) {
                let mut item = orig.clone();
                let new_id = format!("{}-copy-{}", orig.id, short_uuid());
                item.id = new_id.clone();
                item.pos += vec2(28.0, 28.0);
                item.selected = true;
                let mut meta = self.meta_for(orig);
                meta.locked = false;
                clones.push((item, meta));
            }
        }
        for item in &mut self.items {
            item.selected = false;
        }
        self.selected_ids.clear();
        let mut new_ids = Vec::with_capacity(clones.len());
        for (mut item, meta) in clones {
            self.next_z += 1;
            item.z = self.next_z;
            let id = item.id.clone();
            self.meta.insert(id.clone(), meta);
            self.selected_ids.push(id.clone());
            self.items.push(item);
            new_ids.push(id);
        }
        new_ids
    }

    /// 删除当前所有选中且未锁定的节点（锁定节点受保护）。返回实际删除数。
    pub fn delete_selected(&mut self) -> usize {
        self.sync_selected_ids_from_items();
        let removable: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.selected && !self.is_locked(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if removable.is_empty() {
            return 0;
        }
        self.push_undo();
        let removed_count = removable.len();
        self.items.retain(|i| !removable.iter().any(|r| r == &i.id));
        for id in &removable {
            self.meta.remove(id);
        }
        self.selected_ids.retain(|id| !removable.iter().any(|r| r == id));
        removed_count
    }

    // ── 多选 & 框选 ──

    fn sync_selected_ids_from_items(&mut self) {
        self.selected_ids.retain(|id| {
            self.items.iter().any(|item| &item.id == id && item.selected)
        });
        for item in &self.items {
            if item.selected && !self.selected_ids.iter().any(|id| id == &item.id) {
                self.selected_ids.push(item.id.clone());
            }
        }
    }

    fn apply_selected_ids_to_items(&mut self) {
        for item in &mut self.items {
            item.selected = self.selected_ids.iter().any(|id| id == &item.id);
        }
    }

    /// 单选某个节点（传 `None` 清空选区）。返回选区是否变化。
    pub fn select_only(&mut self, id: Option<&str>) -> bool {
        self.sync_selected_ids_from_items();
        let next = match id {
            Some(target) if self.items.iter().any(|i| i.id == target && self.is_visible(&i.id)) => {
                vec![target.to_owned()]
            }
            _ => Vec::new(),
        };
        if self.selected_ids == next {
            return false;
        }
        self.selected_ids = next;
        self.apply_selected_ids_to_items();
        true
    }

    /// 切换指定节点的选中状态（Shift+点击多选用）。
    pub fn toggle_select(&mut self, id: &str) -> bool {
        self.sync_selected_ids_from_items();
        if !self.items.iter().any(|i| i.id == id && self.is_visible(&i.id)) {
            return false;
        }
        if let Some(pos) = self.selected_ids.iter().position(|s| s == id) {
            self.selected_ids.remove(pos);
        } else {
            self.selected_ids.push(id.to_owned());
        }
        self.apply_selected_ids_to_items();
        true
    }

    /// 清空全部选区。
    pub fn clear_selection(&mut self) -> bool {
        self.select_only(None)
    }

    /// 框选：选中所有可见且与 `world_rect` 相交的节点。
    /// `additive = true` 时叠加到已有选区，`false` 时替换选区。
    pub fn select_in_rect(&mut self, world_rect: Rect, additive: bool) -> Vec<String> {
        self.sync_selected_ids_from_items();
        let norm = normalize_rect(world_rect);
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| self.items[i].z);

        let mut hit = Vec::new();
        for idx in order {
            let item = &self.items[idx];
            if !self.is_visible(&item.id) {
                continue;
            }
            if item.rect().intersects(norm) {
                hit.push(item.id.clone());
            }
        }
        if additive {
            for id in &hit {
                if !self.selected_ids.iter().any(|s| s == id) {
                    self.selected_ids.push(id.clone());
                }
            }
        } else {
            self.selected_ids = hit;
        }
        self.apply_selected_ids_to_items();
        self.selected_ids.clone()
    }

    /// 取当前主选中节点（首个选中的可见节点），供属性检查器面板直接使用。
    pub fn selected_node(&self) -> Option<CanvasNode> {
        self.selected_ids
            .iter()
            .find_map(|id| self.get_node(id))
            .or_else(|| self.items.iter().find(|i| i.selected).and_then(|i| self.get_node(&i.id)))
    }

    /// 列出全部画板（Frame）节点（按 z 升序），供导出画板选择器与分镜列表使用。
    pub fn frames(&self) -> Vec<CanvasNode> {
        self.nodes()
            .into_iter()
            .filter(|n| matches!(n.element, DesignElement::Frame { .. }))
            .collect()
    }

    /// 是否存在至少一个当前选中且可见、未锁定的节点。
    pub fn has_movable_selection(&self) -> bool {
        self.items
            .iter()
            .any(|i| i.selected && self.is_visible(&i.id) && !self.is_locked(&i.id))
    }

    /// 选区联合世界包围盒（仅含当前选中的可见节点）。
    pub fn selection_rect(&self) -> Option<Rect> {
        let mut iter = self
            .items
            .iter()
            .filter(|i| i.selected && self.is_visible(&i.id))
            .map(CanvasItem::rect);
        let first = iter.next()?;
        Some(iter.fold(first, |acc, r| acc.union(r)))
    }

    // ── 8 向缩放柄 & 智能磁吸对齐 ──

    /// 屏幕空间 8 方向缩放控制柄命中测试（遍历全部 8 控点取欧氏距离最小者，防止小节点控点重叠误中 NW）。
    pub fn hit_resize_handle(
        &self,
        view: &Viewport,
        screen_origin: Pos2,
        pointer: Pos2,
    ) -> Option<(String, ResizeHandle)> {
        let active = self.single_resizable_item()?;
        let screen_min = view.to_screen(screen_origin, active.pos);
        let screen_rect = Rect::from_min_size(screen_min, active.size * view.zoom);
        let hit_radius = 8.5_f32;
        let mut best: Option<(f32, ResizeHandle)> = None;
        for handle in ResizeHandle::ALL {
            let anchor = handle.anchor_pos(screen_rect);
            let dist = anchor.distance(pointer);
            if dist <= hit_radius && best.is_none_or(|(best_d, _)| dist < best_d) {
                best = Some((dist, handle));
            }
        }
        best.map(|(_, handle)| (active.id.clone(), handle))
    }

    /// 世界空间 8 方向缩放控制柄命中测试（遍历全部 8 控点取欧氏距离最小者）。
    pub fn hit_resize_handle_world(
        &self,
        world_pos: Vec2,
        tolerance_world: f32,
    ) -> Option<(String, ResizeHandle)> {
        let active = self.single_resizable_item()?;
        let rect = active.rect();
        let p = world_pos.to_pos2();
        let mut best: Option<(f32, ResizeHandle)> = None;
        for handle in ResizeHandle::ALL {
            let dist = handle.anchor_pos(rect).distance(p);
            if dist <= tolerance_world && best.is_none_or(|(best_d, _)| dist < best_d) {
                best = Some((dist, handle));
            }
        }
        best.map(|(_, handle)| (active.id.clone(), handle))
    }

    fn single_resizable_item(&self) -> Option<&CanvasItem> {
        let selected: Vec<&CanvasItem> = self
            .items
            .iter()
            .filter(|i| i.selected && self.is_visible(&i.id))
            .collect();
        if selected.len() != 1 {
            return None;
        }
        let item = selected[0];
        if self.is_locked(&item.id) {
            return None;
        }
        Some(item)
    }

    /// 计算移动中的矩形 `moving_rect` 与其它可见节点的智能磁吸偏移与发光参考线。
    pub fn compute_snap_for_rect(
        &self,
        moving_rect: Rect,
        exclude_ids: &[String],
        threshold: f32,
    ) -> (Vec2, Vec<SnapGuide>) {
        let moving_xs = [moving_rect.left(), moving_rect.center().x, moving_rect.right()];
        let moving_ys = [moving_rect.top(), moving_rect.center().y, moving_rect.bottom()];

        let others: Vec<Rect> = self
            .items
            .iter()
            .filter(|item| {
                self.is_visible(&item.id) && !exclude_ids.iter().any(|e| e == &item.id)
            })
            .map(CanvasItem::rect)
            .collect();

        let mut best_dx: Option<f32> = None;
        let mut best_dy: Option<f32> = None;

        for other in &others {
            let other_xs = [other.left(), other.center().x, other.right()];
            for &mx in &moving_xs {
                for &ox in &other_xs {
                    let diff = ox - mx;
                    if diff.abs() <= threshold
                        && best_dx.is_none_or(|cur| diff.abs() < cur.abs())
                    {
                        best_dx = Some(diff);
                    }
                }
            }
            let other_ys = [other.top(), other.center().y, other.bottom()];
            for &my in &moving_ys {
                for &oy in &other_ys {
                    let diff = oy - my;
                    if diff.abs() <= threshold
                        && best_dy.is_none_or(|cur| diff.abs() < cur.abs())
                    {
                        best_dy = Some(diff);
                    }
                }
            }
        }

        let offset = vec2(best_dx.unwrap_or(0.0), best_dy.unwrap_or(0.0));
        let snapped = moving_rect.translate(offset);
        let mut guides = Vec::new();

        if best_dx.is_some() {
            let snapped_xs = [snapped.left(), snapped.center().x, snapped.right()];
            for &sx in &snapped_xs {
                let mut span_min = snapped.top();
                let mut span_max = snapped.bottom();
                let mut matched = false;
                for other in &others {
                    let other_xs = [other.left(), other.center().x, other.right()];
                    if other_xs.iter().any(|&ox| (ox - sx).abs() < 0.5) {
                        matched = true;
                        span_min = span_min.min(other.top());
                        span_max = span_max.max(other.bottom());
                    }
                }
                if matched && !guides.iter().any(|g: &SnapGuide| {
                    g.axis == SnapAxis::Vertical && (g.coord - sx).abs() < 0.5
                }) {
                    guides.push(SnapGuide {
                        axis: SnapAxis::Vertical,
                        coord: sx,
                        span_start: span_min - 12.0,
                        span_end: span_max + 12.0,
                    });
                }
            }
        }

        if best_dy.is_some() {
            let snapped_ys = [snapped.top(), snapped.center().y, snapped.bottom()];
            for &sy in &snapped_ys {
                let mut span_min = snapped.left();
                let mut span_max = snapped.right();
                let mut matched = false;
                for other in &others {
                    let other_ys = [other.top(), other.center().y, other.bottom()];
                    if other_ys.iter().any(|&oy| (oy - sy).abs() < 0.5) {
                        matched = true;
                        span_min = span_min.min(other.left());
                        span_max = span_max.max(other.right());
                    }
                }
                if matched && !guides.iter().any(|g: &SnapGuide| {
                    g.axis == SnapAxis::Horizontal && (g.coord - sy).abs() < 0.5
                }) {
                    guides.push(SnapGuide {
                        axis: SnapAxis::Horizontal,
                        coord: sy,
                        span_start: span_min - 12.0,
                        span_end: span_max + 12.0,
                    });
                }
            }
        }

        (offset, guides)
    }

    /// 整体拖动所有选中且未锁定的节点，可选启用智能磁吸并返回参考线。
    pub fn move_selected_with_snap(&mut self, world_delta: Vec2, snap: bool) -> Vec<SnapGuide> {
        self.sync_selected_ids_from_items();
        let movable_ids: Vec<String> = self
            .items
            .iter()
            .filter(|i| i.selected && self.is_visible(&i.id) && !self.is_locked(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if movable_ids.is_empty() {
            self.active_guides.clear();
            return Vec::new();
        }
        let mut iter = self
            .items
            .iter()
            .filter(|i| movable_ids.iter().any(|m| m == &i.id))
            .map(CanvasItem::rect);
        let Some(first) = iter.next() else {
            return Vec::new();
        };
        let group_rect = iter.fold(first, |acc, r| acc.union(r));
        let candidate_rect = group_rect.translate(world_delta);

        let (snap_offset, guides) = if snap {
            self.compute_snap_for_rect(candidate_rect, &movable_ids, SNAP_THRESHOLD_WORLD)
        } else {
            (Vec2::ZERO, Vec::new())
        };

        let total_delta = world_delta + snap_offset;
        for item in &mut self.items {
            if movable_ids.iter().any(|m| m == &item.id) {
                item.pos += total_delta;
            }
        }
        self.active_guides = guides.clone();
        guides
    }

    /// 基于拖拽起始位置列表与累计位移移动节点（防止低速拖动时被磁吸反复粘死）。
    pub fn move_nodes_from_initial(
        &mut self,
        initial_positions: &[(String, Vec2)],
        total_delta: Vec2,
        snap: bool,
    ) -> Vec<SnapGuide> {
        let movable_ids: Vec<String> = initial_positions
            .iter()
            .filter(|(id, _)| self.is_visible(id) && !self.is_locked(id))
            .map(|(id, _)| id.clone())
            .collect();
        if movable_ids.is_empty() {
            self.active_guides.clear();
            return Vec::new();
        }
        let mut iter = initial_positions.iter().filter_map(|(id, init_pos)| {
            if !movable_ids.iter().any(|m| m == id) {
                return None;
            }
            let item = self.items.iter().find(|i| &i.id == id)?;
            Some(Rect::from_min_size(init_pos.to_pos2(), item.size))
        });
        let Some(first) = iter.next() else {
            return Vec::new();
        };
        let initial_group_rect = iter.fold(first, |acc, r| acc.union(r));
        let candidate_rect = initial_group_rect.translate(total_delta);

        let (snap_offset, guides) = if snap {
            self.compute_snap_for_rect(candidate_rect, &movable_ids, SNAP_THRESHOLD_WORLD)
        } else {
            (Vec2::ZERO, Vec::new())
        };

        let applied_delta = total_delta + snap_offset;
        for (id, init_pos) in initial_positions {
            if movable_ids.iter().any(|m| m == id) {
                if let Some(item) = self.items.iter_mut().find(|i| &i.id == id) {
                    item.pos = *init_pos + applied_delta;
                }
            }
        }
        self.active_guides = guides.clone();
        guides
    }

    /// 实时 8 方向缩放指定节点（最小尺寸保护 `24×24`，锁定节点不可拖改，支持 8px 智能磁吸）。
    pub fn resize_node(
        &mut self,
        id: &str,
        handle: ResizeHandle,
        world_delta: Vec2,
        snap: bool,
    ) -> Vec<SnapGuide> {
        if self.is_locked(id) || !self.is_visible(id) {
            self.active_guides.clear();
            return Vec::new();
        }
        let Some(orig_rect) = self.items.iter().find(|i| i.id == id).map(CanvasItem::rect) else {
            return Vec::new();
        };
        self.resize_node_from_rect(id, orig_rect, handle, world_delta, snap)
    }

    /// 基于缩放起始矩形与累计位移计算新尺寸与磁吸（防止低速缩放时被磁吸线粘死）。
    pub fn resize_node_from_rect(
        &mut self,
        id: &str,
        orig_rect: Rect,
        handle: ResizeHandle,
        world_delta: Vec2,
        snap: bool,
    ) -> Vec<SnapGuide> {
        if self.is_locked(id) || !self.is_visible(id) {
            self.active_guides.clear();
            return Vec::new();
        }

        let mut left = orig_rect.left();
        let mut right = orig_rect.right();
        let mut top = orig_rect.top();
        let mut bottom = orig_rect.bottom();

        let moves_left = matches!(handle, ResizeHandle::NW | ResizeHandle::W | ResizeHandle::SW);
        let moves_right = matches!(handle, ResizeHandle::NE | ResizeHandle::E | ResizeHandle::SE);
        let moves_top = matches!(handle, ResizeHandle::NW | ResizeHandle::N | ResizeHandle::NE);
        let moves_bottom = matches!(handle, ResizeHandle::SW | ResizeHandle::S | ResizeHandle::SE);

        if moves_left {
            left = (left + world_delta.x).min(right - MIN_NODE_SIZE);
        }
        if moves_right {
            right = (right + world_delta.x).max(left + MIN_NODE_SIZE);
        }
        if moves_top {
            top = (top + world_delta.y).min(bottom - MIN_NODE_SIZE);
        }
        if moves_bottom {
            bottom = (bottom + world_delta.y).max(top + MIN_NODE_SIZE);
        }

        let mut guides = Vec::new();
        if snap {
            let others: Vec<Rect> = self
                .items
                .iter()
                .filter(|item| item.id != id && self.is_visible(&item.id))
                .map(CanvasItem::rect)
                .collect();

            if moves_left || moves_right {
                let active_x = if moves_left { left } else { right };
                let mut best: Option<(f32, f32)> = None;
                for other in &others {
                    for ox in [other.left(), other.center().x, other.right()] {
                        let diff = ox - active_x;
                        if diff.abs() <= SNAP_THRESHOLD_WORLD
                            && best.is_none_or(|(bd, _)| diff.abs() < bd.abs())
                        {
                            best = Some((diff, ox));
                        }
                    }
                }
                if let Some((diff, target_x)) = best {
                    let candidate = active_x + diff;
                    let valid = if moves_left {
                        right - candidate >= MIN_NODE_SIZE
                    } else {
                        candidate - left >= MIN_NODE_SIZE
                    };
                    if valid {
                        if moves_left {
                            left = candidate;
                        } else {
                            right = candidate;
                        }
                        let mut span_min = top;
                        let mut span_max = bottom;
                        for other in &others {
                            let xs = [other.left(), other.center().x, other.right()];
                            if xs.iter().any(|&ox| (ox - target_x).abs() < 0.5) {
                                span_min = span_min.min(other.top());
                                span_max = span_max.max(other.bottom());
                            }
                        }
                        guides.push(SnapGuide {
                            axis: SnapAxis::Vertical,
                            coord: target_x,
                            span_start: span_min - 12.0,
                            span_end: span_max + 12.0,
                        });
                    }
                }
            }

            if moves_top || moves_bottom {
                let active_y = if moves_top { top } else { bottom };
                let mut best: Option<(f32, f32)> = None;
                for other in &others {
                    for oy in [other.top(), other.center().y, other.bottom()] {
                        let diff = oy - active_y;
                        if diff.abs() <= SNAP_THRESHOLD_WORLD
                            && best.is_none_or(|(bd, _)| diff.abs() < bd.abs())
                        {
                            best = Some((diff, oy));
                        }
                    }
                }
                if let Some((diff, target_y)) = best {
                    let candidate = active_y + diff;
                    let valid = if moves_top {
                        bottom - candidate >= MIN_NODE_SIZE
                    } else {
                        candidate - top >= MIN_NODE_SIZE
                    };
                    if valid {
                        if moves_top {
                            top = candidate;
                        } else {
                            bottom = candidate;
                        }
                        let mut span_min = left;
                        let mut span_max = right;
                        for other in &others {
                            let ys = [other.top(), other.center().y, other.bottom()];
                            if ys.iter().any(|&oy| (oy - target_y).abs() < 0.5) {
                                span_min = span_min.min(other.left());
                                span_max = span_max.max(other.right());
                            }
                        }
                        guides.push(SnapGuide {
                            axis: SnapAxis::Horizontal,
                            coord: target_y,
                            span_start: span_min - 12.0,
                            span_end: span_max + 12.0,
                        });
                    }
                }
            }
        }

        let new_w = (right - left).max(MIN_NODE_SIZE);
        let new_h = (bottom - top).max(MIN_NODE_SIZE);
        if let Some(item) = self.items.iter_mut().find(|i| i.id == id) {
            item.pos = vec2(left, top);
            item.size = vec2(new_w, new_h);
        }
        self.active_guides = guides.clone();
        guides
    }

    // ── 4 套内置一键海报 / 分镜设计模板 ──

    /// 一键应用内置海报或分镜设计模板（自动记录撤销点，可随时 Ctrl+Z 恢复）。
    pub fn apply_template(&mut self, template: DesignTemplate) -> Vec<String> {
        self.push_undo();
        self.items.clear();
        self.meta.clear();
        self.selected_ids.clear();
        self.active_guides.clear();
        self.next_z = 0;

        let mut created = Vec::new();
        match template {
            DesignTemplate::MoonlightPoster => {
                created.push(self.add_node_raw(CanvasNode::frame(
                    "tpl-moon-frame",
                    "月光封面海报",
                    FramePreset::Cover3x4,
                    [18, 20, 52, 255],
                    vec2(0.0, 0.0),
                )));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-moon-halo",
                        DesignShape::Circle,
                        [134, 152, 255, 58],
                        [210, 218, 255, 40],
                        vec2(520.0, 36.0),
                        vec2(320.0, 320.0),
                    )
                    .with_stroke_width(1.0),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::image(
                        "tpl-moon-hero",
                        "",
                        "",
                        vec2(64.0, 140.0),
                        vec2(772.0, 620.0),
                    )
                    .with_corner_radius(22.0)
                    .with_label("封面主视觉（拖入或替换作品图）"),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-moon-glass",
                        DesignShape::GlassCard,
                        [46, 48, 92, 165],
                        [226, 224, 255, 118],
                        vec2(64.0, 796.0),
                        vec2(772.0, 320.0),
                    )
                    .with_corner_radius(24.0),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-moon-title",
                        "月光视觉 · 创意画册",
                        44.0,
                        [246, 244, 255, 255],
                        vec2(104.0, 840.0),
                        vec2(692.0, 76.0),
                    )
                    .with_text_style(true, true),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-moon-divider",
                        DesignShape::Divider,
                        [185, 168, 255, 190],
                        [185, 168, 255, 190],
                        vec2(230.0, 934.0),
                        vec2(440.0, 24.0),
                    )
                    .with_stroke_width(2.0),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-moon-sub",
                        "MOONLIGHT EDITION · STUDIO ARCHIVE 2026",
                        20.0,
                        [204, 200, 242, 235],
                        vec2(104.0, 976.0),
                        vec2(692.0, 48.0),
                    )
                    .with_text_style(true, false),
                ));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-moon-crescent",
                    StickerKind::CrescentMoon,
                    [236, 224, 255, 240],
                    vec2(82.0, 46.0),
                    vec2(68.0, 68.0),
                )));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-moon-sparkle",
                    StickerKind::Sparkle4,
                    [168, 196, 255, 245],
                    vec2(754.0, 62.0),
                    vec2(58.0, 58.0),
                )));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-moon-butterfly",
                    StickerKind::Butterfly,
                    [196, 174, 255, 238],
                    vec2(736.0, 742.0),
                    vec2(92.0, 76.0),
                )));
                created.push(self.add_node_raw(CanvasNode::note(
                    "tpl-moon-note",
                    "排版提示：点击主图区域替换为图库作品，底部标题和副标题均可在右侧属性栏编辑。",
                    [54, 48, 92, 235],
                    vec2(960.0, 120.0),
                    vec2(260.0, 180.0),
                )));
            }
            DesignTemplate::CinemaStoryboard4 => {
                let shots = [
                    ("S01", "镜号 01 · 开场建立", "全景建立月夜书房氛围，缓慢推镜", vec2(0.0, 0.0)),
                    ("S02", "镜号 02 · 人物近景", "中近景切入人物神态，光影掠过发梢", vec2(1420.0, 0.0)),
                    ("S03", "镜号 03 · 细节特写", "特写光蝶与笔锋触碰，粒子微闪", vec2(0.0, 920.0)),
                    ("S04", "镜号 04 · 尾韵定格", "拉远收尾定格主视觉，叠入片名", vec2(1420.0, 920.0)),
                ];
                for (idx, (code, title, script, origin)) in shots.into_iter().enumerate() {
                    let n = idx + 1;
                    created.push(self.add_node_raw(CanvasNode::frame(
                        format!("tpl-sb-frame-{n}"),
                        title,
                        FramePreset::Widescreen16x9,
                        [14, 16, 34, 255],
                        origin,
                    )));
                    created.push(self.add_node_raw(
                        CanvasNode::image(
                            format!("tpl-sb-img-{n}"),
                            "",
                            "",
                            origin + vec2(32.0, 76.0),
                            vec2(1216.0, 536.0),
                        )
                        .with_corner_radius(14.0)
                        .with_label(title),
                    ));
                    created.push(self.add_node_raw(
                        CanvasNode::shape(
                            format!("tpl-sb-pill-{n}"),
                            DesignShape::Pill,
                            [68, 82, 164, 220],
                            [214, 220, 255, 140],
                            origin + vec2(32.0, 20.0),
                            vec2(148.0, 40.0),
                        ),
                    ));
                    created.push(self.add_node_raw(CanvasNode::sticker(
                        format!("tpl-sb-badge-{n}"),
                        StickerKind::FilmBadge,
                        [220, 226, 255, 240],
                        origin + vec2(44.0, 26.0),
                        vec2(30.0, 28.0),
                    )));
                    created.push(self.add_node_raw(
                        CanvasNode::text(
                            format!("tpl-sb-code-{n}"),
                            code,
                            20.0,
                            [246, 246, 255, 255],
                            origin + vec2(82.0, 24.0),
                            vec2(88.0, 32.0),
                        )
                        .with_text_style(false, true),
                    ));
                    created.push(self.add_node_raw(CanvasNode::text(
                        format!("tpl-sb-caption-{n}"),
                        script,
                        22.0,
                        [224, 224, 248, 240],
                        origin + vec2(36.0, 636.0),
                        vec2(1208.0, 56.0),
                    )));
                    created.push(self.add_node_raw(CanvasNode::note(
                        format!("tpl-sb-note-{n}"),
                        format!("{title}\n运镜备注：{script}"),
                        [44, 48, 82, 232],
                        origin + vec2(0.0, 744.0),
                        vec2(460.0, 112.0),
                    )));
                }
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-sb-arrow-12",
                    StickerKind::ArrowRight,
                    [156, 186, 255, 235],
                    vec2(1306.0, 320.0),
                    vec2(88.0, 72.0),
                )));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-sb-arrow-34",
                    StickerKind::ArrowRight,
                    [156, 186, 255, 235],
                    vec2(1306.0, 1240.0),
                    vec2(88.0, 72.0),
                )));
            }
            DesignTemplate::GlassPromoCard => {
                created.push(self.add_node_raw(CanvasNode::frame(
                    "tpl-promo-frame",
                    "琉璃产品宣传卡",
                    FramePreset::Square1x1,
                    [16, 20, 46, 255],
                    vec2(0.0, 0.0),
                )));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-promo-glow",
                        DesignShape::Circle,
                        [120, 152, 255, 64],
                        [180, 198, 255, 36],
                        vec2(610.0, 60.0),
                        vec2(360.0, 360.0),
                    )
                    .with_stroke_width(1.0),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-promo-card",
                        DesignShape::GlassCard,
                        [44, 46, 88, 170],
                        [228, 226, 255, 130],
                        vec2(64.0, 64.0),
                        vec2(896.0, 896.0),
                    )
                    .with_corner_radius(28.0),
                ));
                created.push(self.add_node_raw(CanvasNode::shape(
                    "tpl-promo-tag",
                    DesignShape::Pill,
                    [118, 138, 245, 210],
                    [236, 236, 255, 150],
                    vec2(112.0, 112.0),
                    vec2(210.0, 44.0),
                )));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-promo-tag-txt",
                        "NEW RELEASE",
                        18.0,
                        [250, 250, 255, 255],
                        vec2(120.0, 120.0),
                        vec2(194.0, 32.0),
                    )
                    .with_text_style(true, true),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::image(
                        "tpl-promo-img",
                        "",
                        "",
                        vec2(112.0, 192.0),
                        vec2(420.0, 692.0),
                    )
                    .with_corner_radius(20.0)
                    .with_label("主商品 / 形象展示图"),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-promo-title",
                        "液态琉璃\n创作工作台",
                        42.0,
                        [246, 244, 255, 255],
                        vec2(568.0, 224.0),
                        vec2(356.0, 136.0),
                    )
                    .with_text_style(false, true),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-promo-divider",
                        DesignShape::Divider,
                        [182, 168, 255, 190],
                        [182, 168, 255, 190],
                        vec2(568.0, 384.0),
                        vec2(320.0, 24.0),
                    )
                    .with_stroke_width(2.0),
                ));
                created.push(self.add_node_raw(CanvasNode::text(
                    "tpl-promo-desc",
                    "· 无限设计板 + 智能磁吸\n· 四格电影分镜直通剪辑\n· 纯 Rust 高清无损导出",
                    22.0,
                    [216, 214, 244, 238],
                    vec2(568.0, 430.0),
                    vec2(356.0, 200.0),
                )));
                created.push(self.add_node_raw(CanvasNode::shape(
                    "tpl-promo-cta",
                    DesignShape::Pill,
                    [138, 160, 255, 230],
                    [242, 242, 255, 170],
                    vec2(568.0, 760.0),
                    vec2(260.0, 68.0),
                )));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-promo-cta-txt",
                        "立即体验 →",
                        24.0,
                        [255, 255, 255, 255],
                        vec2(576.0, 774.0),
                        vec2(244.0, 42.0),
                    )
                    .with_text_style(true, true),
                ));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-promo-sparkle",
                    StickerKind::Sparkle4,
                    [216, 198, 255, 245],
                    vec2(842.0, 108.0),
                    vec2(64.0, 64.0),
                )));
            }
            DesignTemplate::ShortVideoCover => {
                created.push(self.add_node_raw(CanvasNode::frame(
                    "tpl-short-frame",
                    "9:16 竖屏封面",
                    FramePreset::Portrait9x16,
                    [14, 16, 38, 255],
                    vec2(0.0, 0.0),
                )));
                created.push(self.add_node_raw(CanvasNode::shape(
                    "tpl-short-pill",
                    DesignShape::Pill,
                    [82, 92, 178, 224],
                    [224, 226, 255, 150],
                    vec2(44.0, 44.0),
                    vec2(260.0, 52.0),
                )));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-short-film",
                    StickerKind::FilmBadge,
                    [236, 236, 255, 245],
                    vec2(62.0, 54.0),
                    vec2(34.0, 32.0),
                )));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-short-kicker",
                        "EP.01 视觉企划",
                        20.0,
                        [246, 246, 255, 255],
                        vec2(108.0, 54.0),
                        vec2(180.0, 34.0),
                    )
                    .with_text_style(false, true),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::image(
                        "tpl-short-hero",
                        "",
                        "",
                        vec2(40.0, 126.0),
                        vec2(640.0, 740.0),
                    )
                    .with_corner_radius(22.0)
                    .with_label("竖屏主画面"),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::shape(
                        "tpl-short-glass",
                        DesignShape::GlassCard,
                        [40, 42, 86, 186],
                        [226, 224, 255, 136],
                        vec2(40.0, 902.0),
                        vec2(640.0, 326.0),
                    )
                    .with_corner_radius(24.0),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-short-headline",
                        "月光落入画面\n一帧定格心动",
                        46.0,
                        [248, 246, 255, 255],
                        vec2(72.0, 948.0),
                        vec2(576.0, 148.0),
                    )
                    .with_text_style(true, true),
                ));
                created.push(self.add_node_raw(
                    CanvasNode::text(
                        "tpl-short-sub",
                        "点击观看完整 4K 幕后分镜",
                        22.0,
                        [194, 206, 255, 236],
                        vec2(72.0, 1134.0),
                        vec2(576.0, 48.0),
                    )
                    .with_text_style(true, false),
                ));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-short-sparkle",
                    StickerKind::Sparkle4,
                    [172, 204, 255, 245],
                    vec2(614.0, 44.0),
                    vec2(56.0, 56.0),
                )));
                created.push(self.add_node_raw(CanvasNode::sticker(
                    "tpl-short-moon",
                    StickerKind::CrescentMoon,
                    [224, 212, 255, 236],
                    vec2(598.0, 846.0),
                    vec2(72.0, 72.0),
                )));
            }
        }

        if let Some(first_id) = created.first().cloned() {
            self.select_only(Some(&first_id));
        }
        created
    }

    // ── 分镜序列提取 ──

    /// 按画布「从上到下分行、同行内从左到右」的分镜阅读顺序提取 `(label, job_id, asset_id)`。
    ///
    /// 供主界面一键把设计板上的分镜序列推送到视频剪辑时间线。
    pub fn storyboard_image_sequence(&self) -> Vec<(String, String, String)> {
        // 先收集所有可见 Frame，用于给落在画板内的分镜图继承镜号标签与行带定位。
        let frames: Vec<(Rect, String)> = self
            .items
            .iter()
            .filter(|i| self.is_visible(&i.id))
            .filter_map(|i| {
                let meta = self.meta_for(i);
                match meta.element {
                    DesignElement::Frame { label, .. } => {
                        let name = if label.trim().is_empty() {
                            i.label.clone()
                        } else {
                            label
                        };
                        Some((i.rect(), name))
                    }
                    _ => None,
                }
            })
            .collect();

        struct Entry {
            sort_x: f32,
            sort_y: f32,
            band_h: f32,
            z: i64,
            label: String,
            job_id: String,
            asset_id: String,
        }

        let mut entries: Vec<Entry> = Vec::new();
        for item in &self.items {
            if !self.is_visible(&item.id) {
                continue;
            }
            let meta = self.meta_for(item);
            let (mut job_id, mut asset_id) = match &meta.element {
                DesignElement::Image { job_id, asset_id } => (job_id.clone(), asset_id.clone()),
                _ => continue,
            };
            if asset_id.is_empty() {
                let (g_job, g_asset) = split_gallery_ref(item.gallery_id.as_deref());
                if !g_asset.is_empty() {
                    if job_id.is_empty() {
                        job_id = g_job;
                    }
                    asset_id = g_asset;
                }
            }
            if asset_id.is_empty() {
                continue;
            }
            let rect = item.rect();
            let center = rect.center();
            let enclosing_frame = frames.iter().find(|(fr, _)| fr.contains(center));
            let (sort_x, sort_y, band_h, frame_label) = match enclosing_frame {
                Some((fr, flabel)) => (fr.left(), fr.top(), fr.height(), flabel.as_str()),
                None => (rect.left(), rect.top(), rect.height(), ""),
            };
            let label = if !frame_label.trim().is_empty() {
                frame_label.trim().to_owned()
            } else if !item.label.trim().is_empty() {
                item.label.trim().to_owned()
            } else {
                asset_id.clone()
            };
            entries.push(Entry {
                sort_x,
                sort_y,
                band_h: band_h.max(MIN_NODE_SIZE),
                z: item.z,
                label,
                job_id,
                asset_id,
            });
        }

        // 先按 top Y 升序，再做行带聚类（容差 = 行首高度的 50%，至少 40px），同行内按 X 升序。
        entries.sort_by(|a, b| {
            a.sort_y
                .total_cmp(&b.sort_y)
                .then_with(|| a.sort_x.total_cmp(&b.sort_x))
                .then_with(|| a.z.cmp(&b.z))
        });

        let mut rows: Vec<Vec<Entry>> = Vec::new();
        let mut row_anchor_y: f32 = 0.0;
        let mut row_tolerance: f32 = 40.0;
        for entry in entries {
            if let Some(current_row) = rows.last_mut() {
                if (entry.sort_y - row_anchor_y).abs() <= row_tolerance {
                    current_row.push(entry);
                    continue;
                }
            }
            row_anchor_y = entry.sort_y;
            row_tolerance = (entry.band_h * 0.5).max(40.0);
            rows.push(vec![entry]);
        }

        let mut out = Vec::new();
        for mut row in rows {
            row.sort_by(|a, b| {
                a.sort_x
                    .total_cmp(&b.sort_x)
                    .then_with(|| a.sort_y.total_cmp(&b.sort_y))
                    .then_with(|| a.z.cmp(&b.z))
            });
            for e in row {
                out.push((e.label, e.job_id, e.asset_id));
            }
        }
        out
    }

    // ── Core 双向同步（Push & Remote Hot-Sync） ──

    /// 推送前本地校验。
    pub fn validate_for_push(&self) -> Result<(), String> {
        for item in &self.items {
            if !item.pos.x.is_finite() || !item.pos.y.is_finite() {
                return Err(format!("节点 {} 的坐标不是有限数", item.id));
            }
            if !item.size.x.is_finite()
                || !item.size.y.is_finite()
                || item.size.x <= 0.0
                || item.size.y <= 0.0
            {
                return Err(format!("节点 {} 的尺寸非法", item.id));
            }
        }
        Ok(())
    }

    fn serialize_node_for_push(&self, item: &CanvasItem) -> serde_json::Value {
        let meta = self.meta_for(item);
        let core_kind = item.kind.core_kind(Some(&meta.element));
        let mut node = serde_json::json!({
            "id": item.id,
            "kind": core_kind,
            "x": item.pos.x.round().clamp(-10_000_000.0, 10_000_000.0) as i64,
            "y": item.pos.y.round().clamp(-10_000_000.0, 10_000_000.0) as i64,
            "width": item.size.x.round().clamp(0.0, 1_000_000.0) as i64,
            "height": item.size.y.round().clamp(0.0, 1_000_000.0) as i64,
            "z": item.z.clamp(-1_000_000, 1_000_000),
        });
        if let Some(gallery_id) = item
            .gallery_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(256).collect::<String>())
        {
            node["galleryId"] = serde_json::Value::String(gallery_id);
        }
        let name_opt: Option<String> = match &meta.element {
            DesignElement::Shape { shape, .. } => Some(shape.as_str().to_owned()),
            DesignElement::Sticker { kind, .. } => Some(kind.as_str().to_owned()),
            DesignElement::Frame { label, preset, .. } => Some(if label.is_empty() {
                preset.as_str().to_owned()
            } else {
                label.chars().take(256).collect()
            }),
            _ => None,
        };
        if let Some(name) = name_opt.filter(|s| !s.is_empty()) {
            node["name"] = serde_json::Value::String(name);
        }
        let text_source = match &meta.element {
            DesignElement::Text { content, .. } if !content.is_empty() => content.as_str(),
            DesignElement::Note { text, .. } if !text.is_empty() => text.as_str(),
            _ => item.label.as_str(),
        };
        if !text_source.is_empty() {
            let trimmed: String = text_source.chars().take(200).collect();
            node["text"] = serde_json::Value::String(trimmed);
        }
        if let Ok(design_val) = serde_json::to_value(&meta) {
            node["design"] = design_val;
        }
        node
    }

    /// 构造符合 Core `POST /api/v1/canvas/{session}/state` 契约的推送载荷。
    ///
    /// 修复并严格对齐 `studio_core::canvas_state::parse_push`：
    /// - 必填 `updatedAt`：非负整数毫秒时间戳（满足 `required_timestamp` 与 5 分钟时钟偏差校验）；
    /// - 附带 `updatedAtIso`：合法 RFC3339 UTC 字符串（供日志/MCP 审计使用）；
    /// - `nodes` 裁剪至 `<= 48` 条，`nodeCount` 反映真实总数；
    /// - `kind` 严格映射到 Core 合法 8 类，同时在 `design` 扩展字段无损保留全部 Canva 样式；
    /// - `selection.kinds` 去重保序且 `<= 8`，`selection.items` 裁剪至 `<= 16`。
    pub fn push_payload(&self, client_instance: &str, sequence: u64) -> serde_json::Value {
        let instance: String = if client_instance.trim().is_empty() {
            "native-desktop".to_owned()
        } else {
            client_instance.chars().take(64).collect()
        };

        let nodes: Vec<serde_json::Value> = self
            .items
            .iter()
            .take(CORE_MAX_NODES)
            .map(|item| self.serialize_node_for_push(item))
            .collect();

        let selection: Vec<&CanvasItem> = self.items.iter().filter(|i| i.selected).collect();
        let mut payload = serde_json::json!({
            "clientInstance": instance,
            "connected": true,
            "nodeCount": self.items.len().min(100_000),
            "nodes": nodes,
            "sequence": sequence,
            "updatedAt": now_epoch_ms(),
            "updatedAtIso": now_rfc3339_utc(),
        });

        if !selection.is_empty() {
            let mut kinds: Vec<&'static str> = Vec::new();
            for item in &selection {
                let meta = self.meta_for(item);
                let kind_str = item.kind.core_kind(Some(&meta.element));
                if !kinds.contains(&kind_str) && kinds.len() < CORE_MAX_SELECTION_KINDS {
                    kinds.push(kind_str);
                }
            }
            let sel_items: Vec<serde_json::Value> = selection
                .iter()
                .take(CORE_MAX_SELECTION_ITEMS)
                .map(|item| self.serialize_node_for_push(item))
                .collect();
            payload["selection"] = serde_json::json!({
                "count": selection.len().min(1_000),
                "kinds": kinds,
                "items": sel_items,
            });
        }
        payload
    }

    /// 把 Agent 通过 MCP / Core 写入的远程画布状态反序列化并热同步到桌面端设计板。
    ///
    /// - 兼容顶层 `{ "nodes": [...] }`、Core 信封 `{ "data": { "nodes": [...] } }` 及 `{ "canvas": { "nodes": [...] } }`；
    /// - 完整支持 Canva 富 `design` 字段无损还原，也支持 Agent 极简节点描述自动补全排版与样式；
    /// - 自动复用本地已加载的同 `id` / 同 `gallery_id` 纹理，热更新零闪白；
    /// - 自动记录撤销快照，允许用户随时一键撤销 AI 排版。
    pub fn apply_remote_state(&mut self, payload: &serde_json::Value) -> bool {
        let root = payload
            .get("data")
            .filter(|v| v.get("nodes").and_then(|n| n.as_array()).is_some())
            .or_else(|| {
                payload
                    .get("canvas")
                    .filter(|v| v.get("nodes").and_then(|n| n.as_array()).is_some())
            })
            .unwrap_or(payload);

        let Some(raw_nodes) = root.get("nodes").and_then(|v| v.as_array()) else {
            return false;
        };

        // 保留既有纹理以便复用，避免热同步后重新冷加载。
        let mut tex_by_id: HashMap<String, egui::TextureHandle> = HashMap::new();
        let mut tex_by_gallery: HashMap<String, egui::TextureHandle> = HashMap::new();
        for item in &self.items {
            if let Some(tex) = item.texture.as_ref() {
                tex_by_id.insert(item.id.clone(), tex.clone());
                if let Some(gid) = item.gallery_id.as_ref() {
                    tex_by_gallery.insert(gid.clone(), tex.clone());
                }
            }
        }

        let mut next_items: Vec<CanvasItem> = Vec::with_capacity(raw_nodes.len());
        let mut next_meta: HashMap<String, NodeMeta> = HashMap::with_capacity(raw_nodes.len());
        let mut max_z: i64 = 0;

        for (index, raw) in raw_nodes.iter().enumerate() {
            let Some(obj) = raw.as_object() else {
                continue;
            };
            let id = obj
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("remote-node-{}", index + 1));

            let meta = parse_remote_node_meta(obj);
            let kind = meta.element.canvas_kind();

            let default_size = match &meta.element {
                DesignElement::Frame { preset, .. } => preset.size(),
                DesignElement::Image { .. } => vec2(260.0, 260.0),
                DesignElement::Text { .. } => vec2(320.0, 72.0),
                DesignElement::Note { .. } => vec2(240.0, 160.0),
                DesignElement::Sticker { .. } => vec2(72.0, 72.0),
                DesignElement::Shape { shape: DesignShape::Divider, .. } => vec2(320.0, 24.0),
                DesignElement::Shape { .. } => vec2(240.0, 140.0),
            };

            let col = (index % 3) as f32;
            let row = (index / 3) as f32;
            let x = obj
                .get("x")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(col * 300.0);
            let y = obj
                .get("y")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(row * 300.0);
            let w = obj
                .get("width")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(default_size.x);
            let h = obj
                .get("height")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .unwrap_or(default_size.y);

            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                continue;
            }

            let z = obj
                .get("z")
                .and_then(|v| v.as_i64())
                .unwrap_or((index as i64) + 1);
            max_z = max_z.max(z);

            let gallery_id = obj
                .get("galleryId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| meta.element.gallery_ref());

            let label = obj
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .or_else(|| {
                    obj.get("name")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| meta.element.display_label());

            let texture = tex_by_id
                .get(&id)
                .cloned()
                .or_else(|| gallery_id.as_deref().and_then(|g| tex_by_gallery.get(g).cloned()));

            next_items.push(CanvasItem {
                id: id.clone(),
                kind,
                pos: vec2(x, y),
                size: vec2(w.max(MIN_NODE_SIZE), h.max(MIN_NODE_SIZE)),
                z,
                texture,
                gallery_id,
                label,
                selected: false,
            });
            next_meta.insert(id, meta);
        }

        // 如果远程 payload 声明了选区 id（可选扩展），恢复选中；否则清空。
        let mut next_selected: Vec<String> = Vec::new();
        if let Some(sel_items) = root
            .get("selection")
            .and_then(|s| s.get("items"))
            .and_then(|v| v.as_array())
        {
            for s in sel_items {
                if let Some(sid) = s.get("id").and_then(|v| v.as_str()) {
                    if next_items.iter().any(|i| i.id == sid)
                        && !next_selected.iter().any(|x| x == sid)
                    {
                        next_selected.push(sid.to_owned());
                    }
                }
            }
        }
        for item in &mut next_items {
            item.selected = next_selected.iter().any(|id| id == &item.id);
        }

        // 检查是否真有实质变更，避免重复轮询无意义污染 Undo 栈。
        let unchanged = self.items.len() == next_items.len()
            && self.items.iter().zip(next_items.iter()).all(|(a, b)| {
                a.id == b.id
                    && a.kind == b.kind
                    && (a.pos - b.pos).length() < 0.01
                    && (a.size - b.size).length() < 0.01
                    && a.z == b.z
                    && a.gallery_id == b.gallery_id
                    && a.label == b.label
                    && self.meta.get(&a.id) == next_meta.get(&b.id)
            });
        if unchanged {
            return false;
        }

        self.push_undo();
        self.items = next_items;
        self.meta = next_meta;
        self.selected_ids = next_selected;
        self.next_z = max_z.max(self.items.len() as i64);
        self.active_guides.clear();
        self.interaction = BoardInteraction::Idle;
        true
    }

    // ── 纯 Rust 高清 PNG 光栅导出 ──

    /// 使用纯 Rust `image` crate 把指定画板（或当前选中画板 / 全部可见节点包围盒）
    /// 光栅化合成为真实 PNG 落盘，返回导出的像素宽高 `(width, height)`。
    pub fn export_frame_png(
        &self,
        frame_id: Option<&str>,
        resolve_image: impl Fn(&str, &str) -> Option<image::RgbaImage>,
        dest_path: &Path,
    ) -> Result<(u32, u32), String> {
        let (export_rect, base_bg, target_frame_id) = match frame_id {
            Some(fid) => {
                let Some(item) = self.items.iter().find(|i| i.id == fid) else {
                    return Err(format!("未找到指定画板：{fid}"));
                };
                let meta = self.meta_for(item);
                let bg = match meta.element {
                    DesignElement::Frame { bg, .. } => bg,
                    _ => [16, 18, 38, 255],
                };
                (item.rect(), bg, Some(fid.to_owned()))
            }
            None => {
                // 优先取当前选中的可见画板；若无选中画板则取全部可见节点联合包围盒。
                let selected_frame = self.items.iter().find(|i| {
                    i.selected
                        && self.is_visible(&i.id)
                        && matches!(self.meta_for(i).element, DesignElement::Frame { .. })
                });
                if let Some(frame_item) = selected_frame {
                    let bg = match self.meta_for(frame_item).element {
                        DesignElement::Frame { bg, .. } => bg,
                        _ => [16, 18, 38, 255],
                    };
                    (frame_item.rect(), bg, Some(frame_item.id.clone()))
                } else {
                    let Some(bounds) = self.content_rect() else {
                        return Err("画布上没有可导出的可见节点".to_owned());
                    };
                    (bounds, [14, 16, 34, 255], None)
                }
            }
        };

        let world_w = export_rect.width().max(1.0);
        let world_h = export_rect.height().max(1.0);
        let longest = world_w.max(world_h);
        let scale = if longest > MAX_EXPORT_EDGE as f32 {
            MAX_EXPORT_EDGE as f32 / longest
        } else {
            1.0
        };
        let out_w = (world_w * scale).round().clamp(1.0, MAX_EXPORT_EDGE as f32) as u32;
        let out_h = (world_h * scale).round().clamp(1.0, MAX_EXPORT_EDGE as f32) as u32;

        let mut canvas = image::RgbaImage::from_pixel(out_w, out_h, image::Rgba(base_bg));

        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|&i| self.items[i].z);

        for idx in order {
            let item = &self.items[idx];
            if !self.is_visible(&item.id) {
                continue;
            }
            let item_rect = item.rect();
            if !item_rect.intersects(export_rect) {
                continue;
            }
            let meta = self.meta_for(item);
            let opacity = meta.opacity.clamp(0.0, 1.0);
            if opacity <= 0.001 {
                continue;
            }

            // 世界坐标 → 输出画布像素坐标
            let x0 = (item_rect.left() - export_rect.left()) * scale;
            let y0 = (item_rect.top() - export_rect.top()) * scale;
            let rw = (item_rect.width() * scale).max(1.0);
            let rh = (item_rect.height() * scale).max(1.0);

            match &meta.element {
                DesignElement::Frame { bg, .. } => {
                    // 目标主画板底色已铺满；嵌套子画板正常绘制底色与细边。
                    if target_frame_id.as_deref() != Some(item.id.as_str()) {
                        raster_rounded_rect(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            (meta.corner_radius * scale).max(0.0),
                            mul_alpha(*bg, opacity),
                            mul_alpha([210, 214, 248, 70], opacity),
                            (1.5 * scale).max(1.0),
                        );
                    }
                }
                DesignElement::Shape {
                    shape,
                    fill,
                    stroke,
                    stroke_width,
                    corner_radius,
                } => {
                    let fill_c = mul_alpha(*fill, opacity);
                    let stroke_c = mul_alpha(*stroke, opacity);
                    let sw = (*stroke_width * scale).max(0.0);
                    match shape {
                        DesignShape::Rect => {
                            raster_rounded_rect(
                                &mut canvas,
                                x0,
                                y0,
                                rw,
                                rh,
                                (*corner_radius * scale).max(0.0),
                                fill_c,
                                stroke_c,
                                sw,
                            );
                        }
                        DesignShape::Pill => {
                            raster_rounded_rect(
                                &mut canvas,
                                x0,
                                y0,
                                rw,
                                rh,
                                rw.min(rh) * 0.5,
                                fill_c,
                                stroke_c,
                                sw,
                            );
                        }
                        DesignShape::GlassCard => {
                            let rad = (*corner_radius * scale).max(0.0);
                            raster_rounded_rect(&mut canvas, x0, y0, rw, rh, rad, fill_c, stroke_c, sw.max(1.0));
                            // 顶部 1.5px 琉璃高光线
                            let hi_x0 = x0 + rad.min(rw * 0.3);
                            let hi_w = (rw - rad.min(rw * 0.3) * 2.0).max(1.0);
                            raster_filled_rect(
                                &mut canvas,
                                hi_x0,
                                y0 + 1.0,
                                hi_w,
                                (1.5 * scale).max(1.0),
                                mul_alpha([255, 255, 255, 68], opacity),
                            );
                        }
                        DesignShape::Circle => {
                            raster_ellipse(&mut canvas, x0, y0, rw, rh, fill_c, stroke_c, sw);
                        }
                        DesignShape::Divider => {
                            let line_h = sw.max(2.0 * scale).max(1.0);
                            let cy = y0 + rh * 0.5 - line_h * 0.5;
                            raster_divider(&mut canvas, x0, cy, rw, line_h, fill_c);
                        }
                    }
                }
                DesignElement::Image { job_id, asset_id } => {
                    let (resolved_job, resolved_asset) = if asset_id.is_empty() {
                        split_gallery_ref(item.gallery_id.as_deref())
                    } else {
                        (job_id.clone(), asset_id.clone())
                    };
                    let rad = (meta.corner_radius * scale).max(0.0);
                    let src_opt = if !resolved_asset.is_empty() {
                        resolve_image(&resolved_job, &resolved_asset)
                    } else {
                        None
                    };
                    if let Some(src_img) = src_opt {
                        let dst_w = rw.round().max(1.0) as u32;
                        let dst_h = rh.round().max(1.0) as u32;
                        let resized = if src_img.width() == dst_w && src_img.height() == dst_h {
                            src_img
                        } else {
                            image::imageops::resize(
                                &src_img,
                                dst_w,
                                dst_h,
                                image::imageops::FilterType::CatmullRom,
                            )
                        };
                        raster_image_rounded(&mut canvas, &resized, x0, y0, rad, opacity);
                    } else {
                        // 无图占位：深色琉璃框 + 细边
                        raster_rounded_rect(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            rad,
                            mul_alpha([26, 30, 56, 220], opacity),
                            mul_alpha([176, 186, 236, 90], opacity),
                            (1.5 * scale).max(1.0),
                        );
                    }
                }
                DesignElement::Sticker { kind, tint } => {
                    raster_sticker(&mut canvas, *kind, x0, y0, rw, rh, mul_alpha(*tint, opacity));
                }
                DesignElement::Text {
                    content,
                    font_size,
                    color,
                    align_center,
                    bold,
                } => {
                    let text = if content.is_empty() {
                        item.label.as_str()
                    } else {
                        content.as_str()
                    };
                    raster_text_block(
                        &mut canvas,
                        text,
                        x0,
                        y0,
                        rw,
                        rh,
                        (*font_size * scale).max(8.0),
                        mul_alpha(*color, opacity),
                        *align_center,
                        *bold,
                    );
                }
                DesignElement::Note { text, color } => {
                    let body = if text.is_empty() {
                        item.label.as_str()
                    } else {
                        text.as_str()
                    };
                    let rad = (meta.corner_radius * scale).max(6.0);
                    raster_rounded_rect(
                        &mut canvas,
                        x0,
                        y0,
                        rw,
                        rh,
                        rad,
                        mul_alpha(*color, opacity),
                        mul_alpha([224, 218, 255, 110], opacity),
                        (1.2 * scale).max(1.0),
                    );
                    // 顶部彩色便签条
                    raster_filled_rect(
                        &mut canvas,
                        x0 + rad * 0.5,
                        y0 + 3.0 * scale,
                        (rw - rad).max(1.0),
                        (4.0 * scale).max(2.0),
                        mul_alpha([168, 186, 255, 180], opacity),
                    );
                    let pad = 12.0 * scale;
                    raster_text_block(
                        &mut canvas,
                        body,
                        x0 + pad,
                        y0 + pad + 6.0 * scale,
                        (rw - pad * 2.0).max(8.0),
                        (rh - pad * 2.0).max(8.0),
                        (14.0 * scale).max(8.0),
                        mul_alpha([240, 240, 255, 240], opacity),
                        false,
                        false,
                    );
                }
            }
        }

        if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建导出目录失败：{e}"))?;
        }
        let mut png_bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(canvas)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .map_err(|e| format!("编码 PNG 失败：{e}"))?;
        std::fs::write(dest_path, png_bytes.into_inner())
            .map_err(|e| format!("写入 PNG 文件失败：{e}"))?;
        Ok((out_w, out_h))
    }
}

// ─────────────────────────────── 远程 JSON 解析辅助 ───────────────────────────────

fn split_gallery_ref(raw: Option<&str>) -> (String, String) {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (String::new(), String::new());
    };
    if let Some((job, asset)) = text.split_once(':') {
        (job.to_owned(), asset.to_owned())
    } else {
        (String::new(), text.to_owned())
    }
}

fn parse_rgba(val: Option<&serde_json::Value>, fallback: [u8; 4]) -> [u8; 4] {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return fallback;
    };
    if arr.len() < 3 {
        return fallback;
    }
    let c = |idx: usize, def: u8| -> u8 {
        arr.get(idx)
            .and_then(|v| v.as_u64())
            .map(|n| n.min(255) as u8)
            .unwrap_or(def)
    };
    [c(0, fallback[0]), c(1, fallback[1]), c(2, fallback[2]), c(3, fallback[3])]
}

fn parse_remote_node_meta(obj: &serde_json::Map<String, serde_json::Value>) -> NodeMeta {
    // 1. 优先尝试完整 Canva `design` 元数据无损反序列化，并用顶层 `name`/`text`/`galleryId` 覆盖同步，
    //    确保 Agent 直接修改顶层字段时不被旧 `design` 盖掉。
    if let Some(design_val) = obj.get("design") {
        if let Ok(mut meta) = serde_json::from_value::<NodeMeta>(design_val.clone()) {
            meta.opacity = meta.opacity.clamp(0.0, 1.0);
            meta.corner_radius = meta.corner_radius.max(0.0);

            let top_name = obj
                .get("name")
                .or_else(|| obj.get("label"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let top_text = obj
                .get("text")
                .or_else(|| obj.get("content"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let top_gallery = obj.get("galleryId").and_then(|v| v.as_str());
            let top_job = obj
                .get("jobId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let top_asset = obj
                .get("assetId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());

            match &mut meta.element {
                DesignElement::Text { content, .. } => {
                    if let Some(t) = top_text {
                        let current_prefix: String = content.chars().take(200).collect();
                        if t != current_prefix {
                            *content = t.to_owned();
                        }
                    } else if let Some(n) = top_name {
                        if content.is_empty() {
                            *content = n.to_owned();
                        }
                    }
                }
                DesignElement::Note { text, .. } => {
                    if let Some(t) = top_text {
                        let current_prefix: String = text.chars().take(200).collect();
                        if t != current_prefix {
                            *text = t.to_owned();
                        }
                    } else if let Some(n) = top_name {
                        if text.is_empty() {
                            *text = n.to_owned();
                        }
                    }
                }
                DesignElement::Frame { label, .. } => {
                    if let Some(n) = top_name {
                        *label = n.to_owned();
                    }
                }
                DesignElement::Image { job_id, asset_id } => {
                    if let Some(gid) = top_gallery.filter(|s| !s.trim().is_empty()) {
                        let (j, a) = split_gallery_ref(Some(gid));
                        if !j.is_empty() {
                            *job_id = j;
                        }
                        if !a.is_empty() {
                            *asset_id = a;
                        }
                    }
                    if let Some(j) = top_job {
                        *job_id = j.to_owned();
                    }
                    if let Some(a) = top_asset {
                        *asset_id = a.to_owned();
                    }
                }
                _ => {}
            }
            return meta;
        }
    }

    // 2. 兼容 MCP Agent / Core 精简 JSON。
    let kind_str = obj
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or("other");
    let text_str = obj
        .get("text")
        .or_else(|| obj.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let name_str = obj
        .get("name")
        .or_else(|| obj.get("label"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();

    let element = match kind_str.trim().to_ascii_lowercase().as_str() {
        "image" => {
            let (mut job_id, mut asset_id) =
                split_gallery_ref(obj.get("galleryId").and_then(|v| v.as_str()));
            if let Some(j) = obj.get("jobId").and_then(|v| v.as_str()) {
                job_id = j.to_owned();
            }
            if let Some(a) = obj.get("assetId").and_then(|v| v.as_str()) {
                asset_id = a.to_owned();
            }
            DesignElement::Image { job_id, asset_id }
        }
        "text" => DesignElement::Text {
            content: if text_str.is_empty() { name_str } else { text_str },
            font_size: obj
                .get("fontSize")
                .and_then(|v| v.as_f64())
                .map(|v| (v as f32).clamp(8.0, 180.0))
                .unwrap_or_else(default_font_size),
            color: parse_rgba(obj.get("color"), default_text_color()),
            align_center: obj.get("alignCenter").and_then(|v| v.as_bool()).unwrap_or(false),
            bold: obj.get("bold").and_then(|v| v.as_bool()).unwrap_or(false),
        },
        "note" => DesignElement::Note {
            text: if text_str.is_empty() { name_str } else { text_str },
            color: parse_rgba(obj.get("color"), default_note_color()),
        },
        "frame" => {
            let preset = obj
                .get("preset")
                .and_then(|v| v.as_str())
                .map(FramePreset::from_str)
                .unwrap_or_else(|| {
                    let w = obj.get("width").and_then(|v| v.as_f64()).unwrap_or(1280.0) as f32;
                    let h = obj.get("height").and_then(|v| v.as_f64()).unwrap_or(720.0) as f32;
                    FramePreset::infer_from_size(vec2(w, h))
                });
            DesignElement::Frame {
                label: if name_str.is_empty() { text_str } else { name_str },
                preset,
                bg: parse_rgba(obj.get("bg"), default_frame_bg()),
            }
        }
        "geo" | "shape" => {
            let shape_name = obj
                .get("shape")
                .and_then(|v| v.as_str())
                .unwrap_or(name_str.as_str());
            DesignElement::Shape {
                shape: DesignShape::from_str(shape_name),
                fill: parse_rgba(obj.get("fill"), default_shape_fill()),
                stroke: parse_rgba(obj.get("stroke"), default_shape_stroke()),
                stroke_width: obj
                    .get("strokeWidth")
                    .and_then(|v| v.as_f64())
                    .map(|v| (v as f32).max(0.0))
                    .unwrap_or_else(default_stroke_width),
                corner_radius: obj
                    .get("cornerRadius")
                    .and_then(|v| v.as_f64())
                    .map(|v| (v as f32).max(0.0))
                    .unwrap_or_else(default_corner_radius),
            }
        }
        "sticker" | "arrow" => {
            let sk = if kind_str.eq_ignore_ascii_case("arrow") {
                StickerKind::ArrowRight
            } else {
                let s = obj
                    .get("sticker")
                    .and_then(|v| v.as_str())
                    .unwrap_or(name_str.as_str());
                StickerKind::from_str(s)
            };
            DesignElement::Sticker {
                kind: sk,
                tint: parse_rgba(obj.get("tint").or_else(|| obj.get("color")), default_sticker_tint()),
            }
        }
        _ => {
            if !text_str.is_empty() {
                DesignElement::Note { text: text_str, color: default_note_color() }
            } else {
                DesignElement::Shape {
                    shape: DesignShape::Rect,
                    fill: default_shape_fill(),
                    stroke: default_shape_stroke(),
                    stroke_width: default_stroke_width(),
                    corner_radius: default_corner_radius(),
                }
            }
        }
    };

    let mut meta = NodeMeta::from_element(element);
    if let Some(op) = obj.get("opacity").and_then(|v| v.as_f64()) {
        meta.opacity = (op as f32).clamp(0.0, 1.0);
    }
    if let Some(rad) = obj.get("cornerRadius").and_then(|v| v.as_f64()) {
        meta.corner_radius = (rad as f32).max(0.0);
    }
    if let Some(locked) = obj.get("locked").and_then(|v| v.as_bool()) {
        meta.locked = locked;
    }
    if let Some(visible) = obj.get("visible").and_then(|v| v.as_bool()) {
        meta.visible = visible;
    }
    meta
}

// ─────────────────────────────── 交互渲染引擎 ───────────────────────────────

/// 画布交互结果：调用方据此决定要不要把状态推给 Core。
#[derive(Default)]
pub struct CanvasResponse {
    /// 视口变了（平移/缩放/适应）。
    pub view_changed: bool,
    /// 节点被拖动过。
    pub moved: Option<String>,
    /// 选中项变了。
    pub selection_changed: bool,
    /// 节点被 8 向缩放柄改变过尺寸。
    pub resized: Option<String>,
    /// 任意结构变更（拖动 / 缩放 / 选区变化）。
    pub structure_changed: bool,
    /// 当前活跃的智能磁吸对齐参考线。
    pub active_guides: Vec<SnapGuide>,
}

/// 把整块可画设计板画出来并处理完整交互。
///
/// 交互约定：
/// - 滚轮缩放（以光标为锚点）
/// - 空白处拖拽 = 平移画布；Shift + 空白处拖拽 = 框选（Marquee Selection）
/// - 选中节点的 8 方向控制柄拖拽 = 实时缩放 + 8px 智能磁吸对齐（最小 24×24，锁定保护）
/// - 节点上拖拽 = 拖动单选或多选节点集合 + 8px 智能磁吸对齐
/// - 点节点 = 单选；Shift + 点节点 = 增减多选；点空白 = 取消选中
pub fn draw_canvas(
    ui: &mut egui::Ui,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    rect: Rect,
    resolve_texture: &dyn Fn(&str) -> Option<egui::TextureHandle>,
) -> CanvasResponse {
    doc.sync_selected_ids_from_items();
    let mut out = CanvasResponse::default();

    // 背景板与点阵网格
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(12),
        Color32::from_rgba_unmultiplied(10, 12, 22, 210),
    );
    draw_grid(ui, rect, view);

    let response = ui.interact(rect, ui.id().with("canvas_surface"), egui::Sense::click_and_drag());
    let origin = rect.min;
    let shift_down = ui.input(|i| i.modifiers.shift);

    // ---- 1. 滚轮缩放 ----
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.01 {
            let anchor = ui.ctx().pointer_hover_pos().unwrap_or(rect.center());
            let factor = (1.0 + scroll * 0.0018).clamp(0.9, 1.1);
            view.zoom_at(origin, anchor, factor);
            out.view_changed = true;
        }
    }

    // ---- 2. 悬停命中测试（先测 8 向缩放柄，再测世界坐标可见节点）----
    let pointer = ui.ctx().pointer_hover_pos().or_else(|| response.interact_pointer_pos());
    let hovered_handle = pointer.and_then(|p| {
        if !rect.contains(p) {
            return None;
        }
        doc.hit_resize_handle(view, origin, p)
    });
    if let Some((_, handle)) = hovered_handle {
        ui.ctx().set_cursor_icon(handle.cursor());
    }

    let hovered_id = pointer.and_then(|p| {
        if !rect.contains(p) {
            return None;
        }
        let world = view.to_world(origin, p);
        hit_topmost_visible_node(doc, world)
    });

    // ---- 3. 拖拽状态机（缩放柄 / 拖动节点 / Shift 框选 / 平移视口）----
    if response.drag_started() {
        let start_pos = response.interact_pointer_pos().or(pointer);
        if let Some(p) = start_pos {
            let start_world = view.to_world(origin, p);
            if let Some((node_id, handle)) = doc.hit_resize_handle(view, origin, p) {
                if let Some(initial_rect) =
                    doc.items.iter().find(|i| i.id == node_id).map(CanvasItem::rect)
                {
                    doc.interaction = BoardInteraction::ResizingNode {
                        node_id,
                        handle,
                        start_pointer_world: start_world,
                        initial_rect,
                        undo_pushed: false,
                    };
                }
            } else if let Some(hit_id) = hit_topmost_visible_node(doc, start_world) {
                if !doc.selected_ids.iter().any(|s| s == &hit_id) {
                    if shift_down {
                        doc.toggle_select(&hit_id);
                    } else {
                        doc.select_only(Some(&hit_id));
                    }
                    out.selection_changed = true;
                }
                let initial_positions: Vec<(String, Vec2)> = doc
                    .items
                    .iter()
                    .filter(|i| i.selected && doc.is_visible(&i.id) && !doc.is_locked(&i.id))
                    .map(|i| (i.id.clone(), i.pos))
                    .collect();
                doc.interaction = BoardInteraction::DraggingNodes {
                    start_pointer_world: start_world,
                    initial_positions,
                    undo_pushed: false,
                };
            } else if shift_down {
                doc.interaction = BoardInteraction::Marquee {
                    start_world,
                    current_world: start_world,
                    additive: true,
                };
            } else {
                doc.interaction = BoardInteraction::Panning;
            }
        }
    }

    if response.dragged() {
        let delta_screen = response.drag_delta();
        let delta_world = delta_screen / view.zoom;
        let current_world_opt = pointer.map(|p| view.to_world(origin, p));
        let interaction = doc.interaction.clone();
        match interaction {
            BoardInteraction::ResizingNode {
                node_id,
                handle,
                start_pointer_world,
                initial_rect,
                undo_pushed,
            } => {
                ui.ctx().set_cursor_icon(handle.cursor());
                let total_delta = current_world_opt
                    .map(|cw| cw - start_pointer_world)
                    .unwrap_or(delta_world);
                if (delta_world.length_sq() > 1e-6 || total_delta.length_sq() > 1e-6)
                    && !doc.is_locked(&node_id)
                {
                    if !undo_pushed {
                        doc.push_undo();
                        doc.interaction = BoardInteraction::ResizingNode {
                            node_id: node_id.clone(),
                            handle,
                            start_pointer_world,
                            initial_rect,
                            undo_pushed: true,
                        };
                    }
                    let guides = doc.resize_node_from_rect(
                        &node_id,
                        initial_rect,
                        handle,
                        total_delta,
                        !shift_down,
                    );
                    out.resized = Some(node_id.clone());
                    out.moved = Some(node_id);
                    out.active_guides = guides;
                }
            }
            BoardInteraction::DraggingNodes {
                start_pointer_world,
                initial_positions,
                undo_pushed,
            } => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                let total_delta = current_world_opt
                    .map(|cw| cw - start_pointer_world)
                    .unwrap_or(delta_world);
                if !initial_positions.is_empty()
                    && (delta_world.length_sq() > 1e-6 || total_delta.length_sq() > 1e-6)
                {
                    if !undo_pushed {
                        doc.push_undo();
                        doc.interaction = BoardInteraction::DraggingNodes {
                            start_pointer_world,
                            initial_positions: initial_positions.clone(),
                            undo_pushed: true,
                        };
                    }
                    let guides =
                        doc.move_nodes_from_initial(&initial_positions, total_delta, !shift_down);
                    if let Some((first_moved, _)) = initial_positions.first() {
                        out.moved = Some(first_moved.clone());
                    }
                    out.active_guides = guides;
                }
            }
            BoardInteraction::Marquee {
                start_world,
                additive,
                ..
            } => {
                if let Some(p) = pointer {
                    let current_world = view.to_world(origin, p);
                    doc.interaction = BoardInteraction::Marquee {
                        start_world,
                        current_world,
                        additive,
                    };
                }
            }
            BoardInteraction::Panning => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                view.offset -= delta_world;
                out.view_changed = true;
            }
            BoardInteraction::Idle => {
                // 兜底：若从帧外拖入，按旧逻辑处理。
                match hovered_id.as_deref() {
                    Some(id) if !doc.is_locked(id) => {
                        if let Some(item) = doc.items.iter_mut().find(|i| i.id == id) {
                            item.pos += delta_world;
                            out.moved = Some(id.to_owned());
                        }
                    }
                    _ => {
                        view.offset -= delta_world;
                        out.view_changed = true;
                    }
                }
            }
        }
    }

    if response.drag_stopped() {
        let ended = std::mem::take(&mut doc.interaction);
        if let BoardInteraction::Marquee {
            start_world,
            current_world,
            additive,
        } = ended
        {
            let marquee_rect = rect_from_two_points(start_world.to_pos2(), current_world.to_pos2());
            doc.select_in_rect(marquee_rect, additive);
            out.selection_changed = true;
        }
        doc.active_guides.clear();
    }

    // ---- 4. 点击选中 ----
    if response.clicked() {
        let target = pointer.and_then(|p| {
            let world = view.to_world(origin, p);
            hit_topmost_visible_node(doc, world)
        });
        let changed = match target {
            Some(id) if shift_down => doc.toggle_select(&id),
            Some(id) => doc.select_only(Some(&id)),
            None => doc.clear_selection(),
        };
        if changed {
            out.selection_changed = true;
        }
    }

    out.structure_changed =
        out.moved.is_some() || out.resized.is_some() || out.selection_changed;

    // ---- 5. 按 z 升序绘制全部可见节点 ----
    let painter = ui.painter().with_clip_rect(rect);
    let mut order: Vec<usize> = (0..doc.items.len()).collect();
    order.sort_by_key(|&i| doc.items[i].z);

    for index in order {
        let item = &doc.items[index];
        let meta = doc.meta_for(item);
        if !meta.visible {
            continue;
        }
        let screen_min = view.to_screen(origin, item.pos);
        let screen_rect = Rect::from_min_size(screen_min, item.size * view.zoom);
        if !rect.expand(48.0).intersects(screen_rect) {
            continue;
        }

        let opacity = meta.opacity.clamp(0.0, 1.0);
        let hovered = hovered_id.as_deref() == Some(item.id.as_str());
        paint_node(
            &painter,
            item,
            &meta,
            screen_rect,
            view.zoom,
            opacity,
            resolve_texture,
        );

        // 选中 / 悬停描边
        let stroke_rad = CornerRadius::same((meta.corner_radius * view.zoom).clamp(0.0, 255.0) as u8);
        if item.selected {
            let border_color = if meta.locked {
                Color32::from_rgb(240, 200, 120)
            } else {
                Color32::from_rgb(138, 168, 255)
            };
            painter.rect_stroke(
                screen_rect,
                stroke_rad,
                Stroke::new(2.0_f32, border_color),
                StrokeKind::Outside,
            );
            if meta.locked {
                paint_lock_badge(&painter, screen_rect);
            }
        } else if hovered {
            painter.rect_stroke(
                screen_rect,
                stroke_rad,
                Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(150, 178, 255, 160)),
                StrokeKind::Outside,
            );
        }
    }

    // ---- 6. 绘制单选节点的 8 方向发光缩放控制柄 ----
    if let Some(active) = doc.single_resizable_item() {
        let screen_min = view.to_screen(origin, active.pos);
        let screen_rect = Rect::from_min_size(screen_min, active.size * view.zoom);
        for handle in ResizeHandle::ALL {
            let center = handle.anchor_pos(screen_rect);
            let is_hot = hovered_handle.as_ref().is_some_and(|(_, h)| *h == handle);
            let r = if is_hot { 5.6 } else { 4.5 };
            // 发光柔晕
            painter.circle_filled(
                center,
                r + 3.2,
                Color32::from_rgba_unmultiplied(142, 172, 255, if is_hot { 110 } else { 58 }),
            );
            painter.circle_filled(center, r, Color32::from_rgb(246, 248, 255));
            painter.circle_stroke(
                center,
                r,
                Stroke::new(1.5_f32, Color32::from_rgb(104, 140, 255)),
            );
        }
    }

    // ---- 7. 绘制智能磁吸发光对齐辅助线 ----
    for guide in &doc.active_guides {
        let (a, b) = match guide.axis {
            SnapAxis::Vertical => (
                view.to_screen(origin, vec2(guide.coord, guide.span_start)),
                view.to_screen(origin, vec2(guide.coord, guide.span_end)),
            ),
            SnapAxis::Horizontal => (
                view.to_screen(origin, vec2(guide.span_start, guide.coord)),
                view.to_screen(origin, vec2(guide.span_end, guide.coord)),
            ),
        };
        // 外晕线 + 青金核心虚线
        painter.line_segment(
            [a, b],
            Stroke::new(3.5_f32, Color32::from_rgba_unmultiplied(110, 224, 210, 44)),
        );
        draw_dashed_line(
            &painter,
            a,
            b,
            6.0,
            4.0,
            Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(128, 240, 224, 235)),
        );
        painter.circle_filled(a, 2.4, Color32::from_rgb(142, 246, 232));
        painter.circle_filled(b, 2.4, Color32::from_rgb(142, 246, 232));
    }

    // ---- 8. 绘制框选 Marquee 透明框 ----
    if let BoardInteraction::Marquee {
        start_world,
        current_world,
        ..
    } = doc.interaction
    {
        let a = view.to_screen(origin, start_world);
        let b = view.to_screen(origin, current_world);
        let mrect = rect_from_two_points(a, b);
        painter.rect_filled(
            mrect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(134, 168, 255, 36),
        );
        painter.rect_stroke(
            mrect,
            CornerRadius::same(4),
            Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(164, 192, 255, 220)),
            StrokeKind::Inside,
        );
    }

    out
}

fn hit_topmost_visible_node(doc: &CanvasDoc, world: Vec2) -> Option<String> {
    let p = world.to_pos2();
    doc.items
        .iter()
        .filter(|item| doc.is_visible(&item.id) && item.rect().contains(p))
        .max_by_key(|item| item.z)
        .map(|item| item.id.clone())
}

fn paint_node(
    painter: &egui::Painter,
    item: &CanvasItem,
    meta: &NodeMeta,
    screen_rect: Rect,
    zoom: f32,
    opacity: f32,
    resolve_texture: &dyn Fn(&str) -> Option<egui::TextureHandle>,
) {
    match &meta.element {
        DesignElement::Frame { label, preset, bg } => {
            // 画板柔和外阴影
            painter.rect_filled(
                screen_rect.expand(4.0),
                CornerRadius::same(8),
                Color32::from_rgba_unmultiplied(4, 6, 18, (80.0 * opacity) as u8),
            );
            painter.rect_filled(
                screen_rect,
                CornerRadius::same(4),
                rgba_to_color32(*bg, opacity),
            );
            painter.rect_stroke(
                screen_rect,
                CornerRadius::same(4),
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(210, 214, 255, (72.0 * opacity) as u8)),
                StrokeKind::Inside,
            );
            let title = if label.is_empty() {
                if item.label.is_empty() {
                    preset.as_str().to_owned()
                } else {
                    item.label.clone()
                }
            } else {
                label.clone()
            };
            let caption = format!("{title}  {}", preset.as_str());
            painter.text(
                pos2(screen_rect.left() + 2.0, screen_rect.top() - 6.0),
                egui::Align2::LEFT_BOTTOM,
                caption,
                FontId::proportional((11.5 * zoom.clamp(0.75, 1.25)).clamp(9.0, 14.0)),
                Color32::from_rgba_unmultiplied(198, 204, 240, (215.0 * opacity) as u8),
            );
        }
        DesignElement::Image { job_id, asset_id } => {
            let rad = CornerRadius::same((meta.corner_radius * zoom).clamp(0.0, 255.0) as u8);
            painter.rect_filled(
                screen_rect,
                rad,
                Color32::from_rgba_unmultiplied(22, 26, 42, (225.0 * opacity) as u8),
            );
            let full_key = (!job_id.is_empty() && !asset_id.is_empty())
                .then(|| format!("{job_id}:{asset_id}"));
            let resolved = item
                .texture
                .clone()
                .or_else(|| full_key.as_deref().and_then(resolve_texture))
                .or_else(|| (!asset_id.is_empty()).then_some(asset_id.as_str()).and_then(resolve_texture))
                .or_else(|| item.gallery_id.as_deref().and_then(resolve_texture));
            if let Some(texture) = resolved.as_ref() {
                let tint = Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * opacity) as u8);
                painter.image(
                    texture.id(),
                    screen_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    tint,
                );
            } else {
                // 精致占位框：对角细光丝 + 说明标签
                let guide = Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(166, 178, 232, (36.0 * opacity) as u8),
                );
                painter.line_segment([screen_rect.left_top(), screen_rect.right_bottom()], guide);
                painter.line_segment([screen_rect.right_top(), screen_rect.left_bottom()], guide);
                let hint = if item.label.is_empty() { "图片层" } else { item.label.as_str() };
                painter.text(
                    screen_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    hint,
                    FontId::proportional((12.0 * zoom).clamp(9.0, 16.0)),
                    Color32::from_rgba_unmultiplied(178, 186, 220, (200.0 * opacity) as u8),
                );
            }
            painter.rect_stroke(
                screen_rect,
                rad,
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, (32.0 * opacity) as u8)),
                StrokeKind::Inside,
            );
        }
        DesignElement::Shape {
            shape,
            fill,
            stroke,
            stroke_width,
            corner_radius,
        } => {
            let fill_c = rgba_to_color32(*fill, opacity);
            let stroke_c = rgba_to_color32(*stroke, opacity);
            let sw = (*stroke_width * zoom).max(0.0);
            match shape {
                DesignShape::Rect => {
                    let rad = CornerRadius::same((*corner_radius * zoom).clamp(0.0, 255.0) as u8);
                    painter.rect_filled(screen_rect, rad, fill_c);
                    if sw > 0.05 {
                        painter.rect_stroke(screen_rect, rad, Stroke::new(sw, stroke_c), StrokeKind::Inside);
                    }
                }
                DesignShape::Pill => {
                    let r = (screen_rect.width().min(screen_rect.height()) * 0.5).clamp(0.0, 255.0) as u8;
                    let rad = CornerRadius::same(r);
                    painter.rect_filled(screen_rect, rad, fill_c);
                    if sw > 0.05 {
                        painter.rect_stroke(screen_rect, rad, Stroke::new(sw, stroke_c), StrokeKind::Inside);
                    }
                }
                DesignShape::GlassCard => {
                    let r_f = (*corner_radius * zoom).clamp(0.0, 255.0);
                    let rad = CornerRadius::same(r_f as u8);
                    painter.rect_filled(
                        screen_rect.expand(4.0 * zoom.clamp(0.5, 1.5)),
                        CornerRadius::same((r_f + 4.0).min(255.0) as u8),
                        Color32::from_rgba_unmultiplied(6, 8, 28, (54.0 * opacity) as u8),
                    );
                    painter.rect_filled(screen_rect, rad, fill_c);
                    painter.rect_stroke(
                        screen_rect,
                        rad,
                        Stroke::new(sw.max(1.0), stroke_c),
                        StrokeKind::Inside,
                    );
                    let inset = r_f.min(screen_rect.width() * 0.35);
                    painter.line_segment(
                        [
                            pos2(screen_rect.left() + inset, screen_rect.top() + 1.0),
                            pos2(screen_rect.right() - inset, screen_rect.top() + 1.0),
                        ],
                        Stroke::new(
                            1.2_f32,
                            Color32::from_rgba_unmultiplied(255, 255, 255, (70.0 * opacity) as u8),
                        ),
                    );
                }
                DesignShape::Circle => {
                    paint_ellipse(painter, screen_rect, fill_c, Stroke::new(sw, stroke_c));
                }
                DesignShape::Divider => {
                    let cy = screen_rect.center().y;
                    painter.line_segment(
                        [pos2(screen_rect.left(), cy), pos2(screen_rect.right(), cy)],
                        Stroke::new(sw.max(1.5), fill_c),
                    );
                }
            }
        }
        DesignElement::Text {
            content,
            font_size,
            color,
            align_center,
            bold,
        } => {
            let text = if content.is_empty() {
                item.label.as_str()
            } else {
                content.as_str()
            };
            let px = (*font_size * zoom).clamp(7.0, 160.0);
            let col = rgba_to_color32(*color, opacity);
            let clipped = painter.with_clip_rect(screen_rect.intersect(painter.clip_rect()));
            let lines: Vec<&str> = text.split('\n').collect();
            let line_h = px * 1.28;
            for (idx, line) in lines.iter().enumerate() {
                let y = screen_rect.top() + 4.0 * zoom + idx as f32 * line_h;
                let (anchor, align) = if *align_center {
                    (pos2(screen_rect.center().x, y), egui::Align2::CENTER_TOP)
                } else {
                    (pos2(screen_rect.left() + 4.0 * zoom, y), egui::Align2::LEFT_TOP)
                };
                clipped.text(anchor, align, *line, FontId::proportional(px), col);
                if *bold {
                    clipped.text(
                        anchor + vec2(0.55, 0.0),
                        align,
                        *line,
                        FontId::proportional(px),
                        col,
                    );
                }
            }
        }
        DesignElement::Sticker { kind, tint } => {
            paint_sticker(painter, *kind, screen_rect, rgba_to_color32(*tint, opacity));
        }
        DesignElement::Note { text, color } => {
            let body = if text.is_empty() {
                item.label.as_str()
            } else {
                text.as_str()
            };
            let rad = CornerRadius::same((meta.corner_radius * zoom).clamp(2.0, 255.0) as u8);
            painter.rect_filled(screen_rect, rad, rgba_to_color32(*color, opacity));
            painter.rect_stroke(
                screen_rect,
                rad,
                Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(226, 222, 255, (86.0 * opacity) as u8),
                ),
                StrokeKind::Inside,
            );
            // 顶部便签色条
            let bar = Rect::from_min_size(
                pos2(screen_rect.left() + 8.0 * zoom, screen_rect.top() + 4.0 * zoom),
                vec2((screen_rect.width() - 16.0 * zoom).max(1.0), (3.0 * zoom).max(1.5)),
            );
            painter.rect_filled(
                bar,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(166, 186, 255, (180.0 * opacity) as u8),
            );
            let pad_x = 10.0 * zoom;
            let pad_top = 12.0 * zoom;
            let wrap_width = (screen_rect.width() - pad_x * 2.0).max(16.0);
            let mut job = egui::text::LayoutJob::simple(
                body.to_owned(),
                FontId::proportional((13.0 * zoom).clamp(8.0, 28.0)),
                Color32::from_rgba_unmultiplied(238, 240, 255, (238.0 * opacity) as u8),
                wrap_width,
            );
            job.wrap.break_anywhere = true;
            let galley = painter.layout_job(job);
            let clipped = painter.with_clip_rect(screen_rect.intersect(painter.clip_rect()));
            clipped.galley(
                screen_rect.min + vec2(pad_x, pad_top),
                galley,
                Color32::WHITE,
            );
        }
    }
}

fn paint_lock_badge(painter: &egui::Painter, rect: Rect) {
    let center = pos2(rect.right() - 12.0, rect.top() + 12.0);
    painter.circle_filled(center, 9.0, Color32::from_rgba_unmultiplied(24, 22, 46, 220));
    painter.circle_stroke(center, 9.0, Stroke::new(1.0_f32, Color32::from_rgb(240, 200, 120)));
    let body = Rect::from_center_size(center + vec2(0.0, 1.8), vec2(7.5, 5.5));
    painter.rect_filled(body, CornerRadius::same(1), Color32::from_rgb(240, 200, 120));
    painter.circle_stroke(
        center + vec2(0.0, -2.0),
        2.6,
        Stroke::new(1.2_f32, Color32::from_rgb(240, 200, 120)),
    );
}

fn paint_ellipse(painter: &egui::Painter, rect: Rect, fill: Color32, stroke: Stroke) {
    let c = rect.center();
    let rx = (rect.width() * 0.5).max(1.0);
    let ry = (rect.height() * 0.5).max(1.0);
    const SEGMENTS: usize = 40;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(c, fill);
    let mut ring = Vec::with_capacity(SEGMENTS);
    for i in 0..SEGMENTS {
        let theta = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
        let pt = pos2(c.x + rx * theta.cos(), c.y + ry * theta.sin());
        mesh.colored_vertex(pt, fill);
        ring.push(pt);
    }
    for i in 0..SEGMENTS {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % SEGMENTS) as u32;
        mesh.add_triangle(0, a, b);
    }
    painter.add(egui::Shape::mesh(mesh));
    if stroke.width > 0.05 {
        for i in 0..SEGMENTS {
            painter.line_segment([ring[i], ring[(i + 1) % SEGMENTS]], stroke);
        }
    }
}

fn paint_sticker(painter: &egui::Painter, kind: StickerKind, rect: Rect, tint: Color32) {
    let c = rect.center();
    let rx = (rect.width() * 0.5).max(2.0);
    let ry = (rect.height() * 0.5).max(2.0);
    match kind {
        StickerKind::Sparkle4 => {
            let mut mesh = egui::Mesh::default();
            let halo = Color32::from_rgba_unmultiplied(tint.r(), tint.g(), tint.b(), tint.a() / 5);
            painter.circle_filled(c, rx.min(ry) * 0.9, halo);
            let pts = [
                pos2(c.x, c.y - ry),
                pos2(c.x + rx * 0.24, c.y - ry * 0.24),
                pos2(c.x + rx, c.y),
                pos2(c.x + rx * 0.24, c.y + ry * 0.24),
                pos2(c.x, c.y + ry),
                pos2(c.x - rx * 0.24, c.y + ry * 0.24),
                pos2(c.x - rx, c.y),
                pos2(c.x - rx * 0.24, c.y - ry * 0.24),
            ];
            mesh.colored_vertex(c, Color32::from_rgba_unmultiplied(255, 255, 255, tint.a()));
            for p in &pts {
                mesh.colored_vertex(*p, tint);
            }
            for i in 0..8u32 {
                mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 8);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        StickerKind::CrescentMoon => {
            let r = rx.min(ry);
            let mut mesh = egui::Mesh::default();
            const STEPS: usize = 24;
            let start = -2.2_f32;
            let end = 2.2_f32;
            let mut outer = Vec::with_capacity(STEPS + 1);
            let mut inner = Vec::with_capacity(STEPS + 1);
            for i in 0..=STEPS {
                let t = i as f32 / STEPS as f32;
                let a = start + (end - start) * t;
                outer.push(pos2(c.x + r * a.cos(), c.y + r * a.sin()));
                let pinch = (t * std::f32::consts::PI).sin();
                let ir = r * (1.0 - 0.52 * pinch);
                inner.push(pos2(c.x + r * 0.28 * pinch + ir * a.cos(), c.y + ir * a.sin()));
            }
            for i in 0..STEPS {
                let base = mesh.vertices.len() as u32;
                mesh.colored_vertex(outer[i], tint);
                mesh.colored_vertex(outer[i + 1], tint);
                mesh.colored_vertex(inner[i + 1], tint);
                mesh.colored_vertex(inner[i], tint);
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        StickerKind::Butterfly => {
            let mut mesh = egui::Mesh::default();
            let wing_hi = Color32::from_rgba_unmultiplied(
                tint.r().saturating_add(30),
                tint.g().saturating_add(30),
                255,
                tint.a(),
            );
            for side in [-1.0_f32, 1.0_f32] {
                let b1 = mesh.vertices.len() as u32;
                mesh.colored_vertex(pos2(c.x, c.y - ry * 0.12), tint);
                mesh.colored_vertex(pos2(c.x + side * rx * 0.98, c.y - ry * 0.85), wing_hi);
                mesh.colored_vertex(pos2(c.x + side * rx * 0.78, c.y + ry * 0.14), tint);
                mesh.add_triangle(b1, b1 + 1, b1 + 2);

                let b2 = mesh.vertices.len() as u32;
                mesh.colored_vertex(pos2(c.x, c.y + ry * 0.08), tint);
                mesh.colored_vertex(pos2(c.x + side * rx * 0.72, c.y + ry * 0.2), wing_hi);
                mesh.colored_vertex(pos2(c.x + side * rx * 0.44, c.y + ry * 0.88), tint);
                mesh.add_triangle(b2, b2 + 1, b2 + 2);
            }
            painter.add(egui::Shape::mesh(mesh));
            painter.line_segment(
                [pos2(c.x, c.y - ry * 0.48), pos2(c.x, c.y + ry * 0.52)],
                Stroke::new(1.5_f32, Color32::from_rgba_unmultiplied(250, 248, 255, tint.a())),
            );
        }
        StickerKind::FilmBadge => {
            let rad = CornerRadius::same((rx.min(ry) * 0.25).clamp(2.0, 12.0) as u8);
            painter.rect_filled(
                rect,
                rad,
                Color32::from_rgba_unmultiplied(24, 28, 54, tint.a()),
            );
            painter.rect_stroke(rect, rad, Stroke::new(1.4_f32, tint), StrokeKind::Inside);
            // 两侧胶片齿孔
            let hole_w = (rect.width() * 0.12).max(2.0);
            let hole_h = (rect.height() * 0.14).max(2.0);
            for row in 0..3 {
                let y = rect.top() + rect.height() * (0.18 + row as f32 * 0.28);
                for x in [rect.left() + rect.width() * 0.08, rect.right() - rect.width() * 0.08 - hole_w] {
                    painter.rect_filled(
                        Rect::from_min_size(pos2(x, y), vec2(hole_w, hole_h)),
                        CornerRadius::same(1),
                        tint,
                    );
                }
            }
            // 中央播放三角
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(pos2(c.x - rx * 0.18, c.y - ry * 0.34), tint);
            mesh.colored_vertex(pos2(c.x + rx * 0.32, c.y), tint);
            mesh.colored_vertex(pos2(c.x - rx * 0.18, c.y + ry * 0.34), tint);
            mesh.add_triangle(0, 1, 2);
            painter.add(egui::Shape::mesh(mesh));
        }
        StickerKind::ArrowRight => {
            let shaft_h = (rect.height() * 0.24).max(2.0);
            let head_x = rect.left() + rect.width() * 0.58;
            let shaft = Rect::from_min_max(
                pos2(rect.left() + rect.width() * 0.06, c.y - shaft_h * 0.5),
                pos2(head_x + 2.0, c.y + shaft_h * 0.5),
            );
            painter.rect_filled(shaft, CornerRadius::same(2), tint);
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(pos2(head_x, rect.top() + rect.height() * 0.14), tint);
            mesh.colored_vertex(pos2(rect.right() - rect.width() * 0.06, c.y), tint);
            mesh.colored_vertex(pos2(head_x, rect.bottom() - rect.height() * 0.14), tint);
            mesh.add_triangle(0, 1, 2);
            painter.add(egui::Shape::mesh(mesh));
        }
    }
}

fn draw_dashed_line(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    dash: f32,
    gap: f32,
    stroke: Stroke,
) {
    let delta = b - a;
    let total = delta.length();
    if total < 0.5 {
        return;
    }
    let dir = delta / total;
    let step = (dash + gap).max(1.0);
    let mut dist = 0.0_f32;
    while dist < total {
        let end = (dist + dash).min(total);
        painter.line_segment([a + dir * dist, a + dir * end], stroke);
        dist += step;
    }
}

/// 点阵背景：跟着视口走，暗示「这张画布是无限的」。
fn draw_grid(ui: &egui::Ui, rect: Rect, view: &Viewport) {
    let step = 40.0 * view.zoom;
    if step < 10.0 {
        return;
    }
    let painter = ui.painter().with_clip_rect(rect);
    let color = Color32::from_rgba_unmultiplied(140, 152, 196, 30);
    let start_x = view.offset.x.rem_euclid(40.0) * view.zoom;
    let start_y = view.offset.y.rem_euclid(40.0) * view.zoom;
    let mut y = rect.top() - start_y;
    while y < rect.bottom() {
        let mut x = rect.left() - start_x;
        while x < rect.right() {
            if y >= rect.top() && x >= rect.left() {
                painter.circle_filled(pos2(x, y), 1.1, color);
            }
            x += step;
        }
        y += step;
    }
}

// ─────────────────────────────── 模块级向后兼容自由函数 ───────────────────────────────

/// 把画布转成 Core 的推送格式（`POST /api/v1/canvas/{session}/state`）。
///
/// 保留模块级自由函数签名，委托给 [`CanvasDoc::push_payload`]。
pub fn push_payload(doc: &CanvasDoc, client_instance: &str, sequence: u64) -> serde_json::Value {
    doc.push_payload(client_instance, sequence)
}

/// 推送前的轻量校验（保留模块级自由函数签名，委托给 [`CanvasDoc::validate_for_push`]）。
pub fn validate_for_push(doc: &CanvasDoc) -> Result<(), String> {
    doc.validate_for_push()
}

// ─────────────────────────────── 几何与颜色小工具 ───────────────────────────────

fn rect_from_two_points(a: Pos2, b: Pos2) -> Rect {
    Rect::from_min_max(
        pos2(a.x.min(b.x), a.y.min(b.y)),
        pos2(a.x.max(b.x), a.y.max(b.y)),
    )
}

fn normalize_rect(r: Rect) -> Rect {
    rect_from_two_points(r.min, r.max)
}

fn rgba_to_color32(c: [u8; 4], opacity: f32) -> Color32 {
    let a = ((c[3] as f32) * opacity.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], a)
}

fn mul_alpha(c: [u8; 4], factor: f32) -> [u8; 4] {
    let a = ((c[3] as f32) * factor.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8;
    [c[0], c[1], c[2], a]
}

fn short_uuid() -> String {
    let text = uuid::Uuid::new_v4().to_string();
    text.chars().take(8).collect()
}

// ─────────────────────────────── 纯 Rust 光栅化合成器 ───────────────────────────────

#[inline]
fn blend_pixel(dst: &mut image::Rgba<u8>, src: [u8; 4], cov: f32) {
    let sa = (src[3] as f32 / 255.0) * cov.clamp(0.0, 1.0);
    if sa <= 0.0005 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0005 {
        return;
    }
    for ch in 0..3 {
        let sc = src[ch] as f32;
        let dc = dst[ch] as f32;
        let out_c = (sc * sa + dc * da * (1.0 - sa)) / out_a;
        dst[ch] = out_c.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// 圆角矩形有向距离函数（内部 < 0，边缘 = 0，外部 > 0）。
#[inline]
fn sdf_rounded_box(px: f32, py: f32, cx: f32, cy: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let r = radius.min(half_w).min(half_h).max(0.0);
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn pixel_bounds(canvas: &image::RgbaImage, x0: f32, y0: f32, w: f32, h: f32, pad: f32) -> (u32, u32, u32, u32) {
    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    let min_x = (x0 - pad).floor().clamp(0.0, cw as f32) as u32;
    let min_y = (y0 - pad).floor().clamp(0.0, ch as f32) as u32;
    let max_x = (x0 + w + pad).ceil().clamp(0.0, cw as f32) as u32;
    let max_y = (y0 + h + pad).ceil().clamp(0.0, ch as f32) as u32;
    (min_x, min_y, max_x, max_y)
}

#[allow(clippy::too_many_arguments)]
fn raster_rounded_rect(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    radius: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_width: f32,
) {
    let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 2.0);
    let cx = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    let hw = w * 0.5;
    let hh = h * 0.5;
    let has_stroke = stroke[3] > 0 && stroke_width > 0.05;

    for y in min_y..max_y {
        let py = y as f32 + 0.5;
        for x in min_x..max_x {
            let px = x as f32 + 0.5;
            let d = sdf_rounded_box(px, py, cx, cy, hw, hh, radius);
            if d > 1.0 {
                continue;
            }
            let fill_cov = (0.5 - d).clamp(0.0, 1.0);
            if fill[3] > 0 && fill_cov > 0.0 {
                blend_pixel(canvas.get_pixel_mut(x, y), fill, fill_cov);
            }
            if has_stroke {
                let inner_cov = (0.5 - (d + stroke_width)).clamp(0.0, 1.0);
                let stroke_cov = (fill_cov - inner_cov).clamp(0.0, 1.0);
                if stroke_cov > 0.0 {
                    blend_pixel(canvas.get_pixel_mut(x, y), stroke, stroke_cov);
                }
            }
        }
    }
}

fn raster_filled_rect(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
) {
    if color[3] == 0 {
        return;
    }
    let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 0.0);
    for y in min_y..max_y {
        for x in min_x..max_x {
            blend_pixel(canvas.get_pixel_mut(x, y), color, 1.0);
        }
    }
}

fn raster_divider(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
) {
    if color[3] == 0 || w <= 0.5 {
        return;
    }
    let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 0.0);
    for y in min_y..max_y {
        for x in min_x..max_x {
            let t = ((x as f32 + 0.5 - x0) / w).clamp(0.0, 1.0);
            // 两端柔和淡出
            let fade = (t * std::f32::consts::PI).sin().powf(0.45);
            blend_pixel(canvas.get_pixel_mut(x, y), color, fade);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_ellipse(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_width: f32,
) {
    let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 2.0);
    let cx = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    let rx = (w * 0.5).max(0.5);
    let ry = (h * 0.5).max(0.5);
    let min_r = rx.min(ry);
    let has_stroke = stroke[3] > 0 && stroke_width > 0.05;

    for y in min_y..max_y {
        let dy = (y as f32 + 0.5 - cy) / ry;
        for x in min_x..max_x {
            let dx = (x as f32 + 0.5 - cx) / rx;
            let norm = (dx * dx + dy * dy).sqrt();
            let dist_px = (norm - 1.0) * min_r;
            if dist_px > 1.0 {
                continue;
            }
            let fill_cov = (0.5 - dist_px).clamp(0.0, 1.0);
            if fill[3] > 0 && fill_cov > 0.0 {
                blend_pixel(canvas.get_pixel_mut(x, y), fill, fill_cov);
            }
            if has_stroke {
                let inner_cov = (0.5 - (dist_px + stroke_width)).clamp(0.0, 1.0);
                let stroke_cov = (fill_cov - inner_cov).clamp(0.0, 1.0);
                if stroke_cov > 0.0 {
                    blend_pixel(canvas.get_pixel_mut(x, y), stroke, stroke_cov);
                }
            }
        }
    }
}

fn raster_image_rounded(
    canvas: &mut image::RgbaImage,
    src: &image::RgbaImage,
    x0: f32,
    y0: f32,
    radius: f32,
    opacity: f32,
) {
    if src.width() == 0 || src.height() == 0 {
        return;
    }
    let w = src.width() as f32;
    let h = src.height() as f32;
    let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 0.0);
    let cx = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    let hw = w * 0.5;
    let hh = h * 0.5;

    for y in min_y..max_y {
        let sy = ((y as f32 - y0).floor() as i32).clamp(0, (src.height() as i32 - 1).max(0)) as u32;
        let py = y as f32 + 0.5;
        for x in min_x..max_x {
            let sx = ((x as f32 - x0).floor() as i32).clamp(0, (src.width() as i32 - 1).max(0)) as u32;
            let px = x as f32 + 0.5;
            let d = sdf_rounded_box(px, py, cx, cy, hw, hh, radius);
            let mask = (0.5 - d).clamp(0.0, 1.0);
            if mask <= 0.0 {
                continue;
            }
            let p = src.get_pixel(sx, sy).0;
            blend_pixel(canvas.get_pixel_mut(x, y), p, mask * opacity);
        }
    }
}

fn raster_triangle(
    canvas: &mut image::RgbaImage,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    color: [u8; 4],
) {
    if color[3] == 0 {
        return;
    }
    let min_x = a.0.min(b.0).min(c.0);
    let max_x = a.0.max(b.0).max(c.0);
    let min_y = a.1.min(b.1).min(c.1);
    let max_y = a.1.max(b.1).max(c.1);
    let (x_start, y_start, x_end, y_end) =
        pixel_bounds(canvas, min_x, min_y, max_x - min_x, max_y - min_y, 1.0);

    let edge = |p0: (f32, f32), p1: (f32, f32), px: f32, py: f32| -> f32 {
        (px - p0.0) * (p1.1 - p0.1) - (py - p0.1) * (p1.0 - p0.0)
    };
    let area = edge(a, b, c.0, c.1);
    if area.abs() < 1e-4 {
        return;
    }
    let sign = area.signum();
    for y in y_start..y_end {
        let py = y as f32 + 0.5;
        for x in x_start..x_end {
            let px = x as f32 + 0.5;
            let e0 = edge(a, b, px, py) * sign;
            let e1 = edge(b, c, px, py) * sign;
            let e2 = edge(c, a, px, py) * sign;
            if e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0 {
                blend_pixel(canvas.get_pixel_mut(x, y), color, 1.0);
            }
        }
    }
}

fn raster_sticker(
    canvas: &mut image::RgbaImage,
    kind: StickerKind,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    tint: [u8; 4],
) {
    let cx = x0 + w * 0.5;
    let cy = y0 + h * 0.5;
    let rx = (w * 0.5).max(1.0);
    let ry = (h * 0.5).max(1.0);
    match kind {
        StickerKind::Sparkle4 => {
            let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 1.0);
            for y in min_y..max_y {
                let ny = ((y as f32 + 0.5 - cy) / ry).abs();
                for x in min_x..max_x {
                    let nx = ((x as f32 + 0.5 - cx) / rx).abs();
                    // 超椭圆星芒：|x|^0.55 + |y|^0.55 <= 1
                    let val = nx.powf(0.55) + ny.powf(0.55);
                    if val <= 1.04 {
                        let cov = ((1.04 - val) / 0.08).clamp(0.0, 1.0);
                        blend_pixel(canvas.get_pixel_mut(x, y), tint, cov);
                    }
                }
            }
        }
        StickerKind::CrescentMoon => {
            let (min_x, min_y, max_x, max_y) = pixel_bounds(canvas, x0, y0, w, h, 1.0);
            let r = rx.min(ry);
            let cut_cx = cx + r * 0.38;
            let cut_cy = cy - r * 0.08;
            let cut_r = r * 0.78;
            for y in min_y..max_y {
                let py = y as f32 + 0.5;
                for x in min_x..max_x {
                    let px = x as f32 + 0.5;
                    let d_outer = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r;
                    let d_inner = cut_r - ((px - cut_cx).powi(2) + (py - cut_cy).powi(2)).sqrt();
                    let d = d_outer.max(d_inner);
                    if d <= 1.0 {
                        let cov = (0.5 - d).clamp(0.0, 1.0);
                        blend_pixel(canvas.get_pixel_mut(x, y), tint, cov);
                    }
                }
            }
        }
        StickerKind::Butterfly => {
            for side in [-1.0_f32, 1.0_f32] {
                raster_triangle(
                    canvas,
                    (cx, cy - ry * 0.12),
                    (cx + side * rx * 0.96, cy - ry * 0.85),
                    (cx + side * rx * 0.76, cy + ry * 0.14),
                    tint,
                );
                raster_triangle(
                    canvas,
                    (cx, cy + ry * 0.08),
                    (cx + side * rx * 0.70, cy + ry * 0.20),
                    (cx + side * rx * 0.42, cy + ry * 0.88),
                    mul_alpha(tint, 0.86),
                );
            }
            raster_filled_rect(
                canvas,
                cx - 1.5,
                cy - ry * 0.45,
                3.0,
                ry * 0.95,
                [250, 248, 255, tint[3]],
            );
        }
        StickerKind::FilmBadge => {
            raster_rounded_rect(
                canvas,
                x0,
                y0,
                w,
                h,
                (w.min(h) * 0.18).max(2.0),
                [24, 28, 54, tint[3]],
                tint,
                (w.min(h) * 0.06).max(1.2),
            );
            let hole_w = (w * 0.12).max(2.0);
            let hole_h = (h * 0.14).max(2.0);
            for row in 0..3 {
                let hy = y0 + h * (0.18 + row as f32 * 0.28);
                raster_filled_rect(canvas, x0 + w * 0.08, hy, hole_w, hole_h, tint);
                raster_filled_rect(canvas, x0 + w - w * 0.08 - hole_w, hy, hole_w, hole_h, tint);
            }
            raster_triangle(
                canvas,
                (cx - rx * 0.18, cy - ry * 0.32),
                (cx + rx * 0.34, cy),
                (cx - rx * 0.18, cy + ry * 0.32),
                tint,
            );
        }
        StickerKind::ArrowRight => {
            let shaft_h = (h * 0.24).max(2.0);
            let head_x = x0 + w * 0.58;
            raster_filled_rect(
                canvas,
                x0 + w * 0.06,
                cy - shaft_h * 0.5,
                (head_x - (x0 + w * 0.06) + 2.0).max(1.0),
                shaft_h,
                tint,
            );
            raster_triangle(
                canvas,
                (head_x, y0 + h * 0.14),
                (x0 + w * 0.94, cy),
                (head_x, y0 + h * 0.86),
                tint,
            );
        }
    }
}

/// 纯 Rust 安全文字光栅器：ASCII 走内置 5×7 位图字形，CJK / 其它字符走等比圆角字形条块，
/// 绝不越界、零外部字体依赖。
#[allow(clippy::too_many_arguments)]
fn raster_text_block(
    canvas: &mut image::RgbaImage,
    text: &str,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    font_size: f32,
    color: [u8; 4],
    align_center: bool,
    bold: bool,
) {
    if text.trim().is_empty() || color[3] == 0 {
        return;
    }
    let scale = (font_size / 7.0).clamp(1.0, 12.0);
    let glyph_w = 5.0 * scale;
    let glyph_h = 7.0 * scale;
    let advance_ascii = 6.0 * scale;
    let advance_wide = 7.5 * scale;
    let line_step = (glyph_h * 1.4).max(10.0);

    let max_y = y0 + h;
    let mut cur_y = y0 + 2.0;

    for raw_line in text.split('\n') {
        if cur_y + glyph_h * 0.5 > max_y {
            break;
        }
        let line_width: f32 = raw_line
            .chars()
            .map(|ch| if ch.is_ascii() { advance_ascii } else { advance_wide })
            .sum::<f32>()
            .min(w);
        let mut cur_x = if align_center {
            x0 + ((w - line_width) * 0.5).max(0.0)
        } else {
            x0 + 2.0
        };
        let max_x = x0 + w;

        for ch in raw_line.chars() {
            let adv = if ch.is_ascii() { advance_ascii } else { advance_wide };
            if cur_x + adv * 0.5 > max_x {
                break;
            }
            if ch.is_ascii() {
                if let Some(rows) = bitmap_5x7(ch.to_ascii_uppercase()) {
                    let px_w = (scale * if bold { 1.18 } else { 1.0 }).max(1.0);
                    let px_h = scale.max(1.0);
                    for (ry, bits) in rows.iter().enumerate() {
                        for rx in 0..5u8 {
                            if (*bits >> (4 - rx)) & 1 == 1 {
                                raster_filled_rect(
                                    canvas,
                                    cur_x + rx as f32 * scale,
                                    cur_y + ry as f32 * scale,
                                    px_w,
                                    px_h,
                                    color,
                                );
                            }
                        }
                    }
                }
            } else if !ch.is_whitespace() {
                // 非 ASCII 字符：绘制精致等比字块条，保证海报排版视觉结构完整。
                let bw = (glyph_w * 1.18).min((max_x - cur_x).max(1.0));
                let bh = (glyph_h * if bold { 0.82 } else { 0.68 }).max(2.0);
                let by = cur_y + (glyph_h - bh) * 0.5;
                raster_rounded_rect(
                    canvas,
                    cur_x,
                    by,
                    bw,
                    bh,
                    (scale * 0.9).max(1.0),
                    mul_alpha(color, if bold { 0.9 } else { 0.72 }),
                    [0, 0, 0, 0],
                    0.0,
                );
            }
            cur_x += adv;
        }
        cur_y += line_step;
    }
}

/// 精简 5×7 ASCII 位图字模（覆盖 A-Z / 0-9 / 常用符号）。
fn bitmap_5x7(ch: char) -> Option<[u8; 7]> {
    let rows = match ch {
        ' ' => return None,
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
        ':' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0x00, 0x0E, 0x0E, 0x0E, 0x0E, 0x00, 0x00],
    };
    Some(rows)
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect, Vec2, pos2};

    fn origin() -> Pos2 {
        pos2(0.0, 0.0)
    }

    #[test]
    fn world_and_screen_round_trip() {
        let vp = Viewport { offset: Vec2::new(120.0, -40.0), zoom: 1.7 };
        let world = Vec2::new(300.0, 220.0);
        let screen = vp.to_screen(origin(), world);
        let back = vp.to_world(origin(), screen);
        assert!((back.x - world.x).abs() < 0.01, "x: {back:?} vs {world:?}");
        assert!((back.y - world.y).abs() < 0.01, "y: {back:?} vs {world:?}");
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_fixed() {
        let mut vp = Viewport::default();
        let anchor = pos2(400.0, 300.0);
        let before = vp.to_world(origin(), anchor);
        vp.zoom_at(origin(), anchor, 2.0);
        let after = vp.to_world(origin(), anchor);
        assert!((before.x - after.x).abs() < 0.01, "x: {before:?} vs {after:?}");
        assert!((before.y - after.y).abs() < 0.01, "y: {before:?} vs {after:?}");
        assert!((vp.zoom - 2.0).abs() < 1e-4);
    }

    #[test]
    fn zoom_is_clamped_to_the_allowed_range() {
        let mut vp = Viewport::default();
        for _ in 0..50 {
            vp.zoom_at(origin(), pos2(10.0, 10.0), 2.0);
        }
        assert!(vp.zoom <= MAX_ZOOM + 1e-4, "zoom={}", vp.zoom);
        for _ in 0..400 {
            vp.zoom_at(origin(), pos2(10.0, 10.0), 0.5);
        }
        assert!(vp.zoom >= MIN_ZOOM - 1e-4, "zoom={}", vp.zoom);
    }

    #[test]
    fn fit_puts_the_content_inside_the_screen() {
        let mut vp = Viewport::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(800.0, 600.0));
        let content = Rect::from_min_size(pos2(-200.0, -100.0), Vec2::new(2000.0, 1000.0));
        vp.fit(screen, Some(content));
        let tl = vp.to_screen(screen.min, content.min.to_vec2());
        let br = vp.to_screen(screen.min, content.max.to_vec2());
        assert!(tl.x >= -1.0 && tl.y >= -1.0, "左上角跑出去了: {tl:?}");
        assert!(
            br.x <= screen.width() + 1.0 && br.y <= screen.height() + 1.0,
            "右下角跑出去了: {br:?}"
        );
    }

    #[test]
    fn fit_with_no_content_resets_the_view() {
        let mut vp = Viewport { offset: Vec2::new(500.0, 500.0), zoom: 3.0 };
        vp.fit(Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(800.0, 600.0)), None);
        assert_eq!(vp.zoom, 1.0);
        assert_eq!(vp.offset, Vec2::ZERO);
    }

    #[test]
    fn adding_an_item_always_puts_it_on_top() {
        let mut doc = CanvasDoc::default();
        let make = |id: &str| CanvasItem {
            id: id.to_owned(),
            kind: CanvasKind::Image,
            pos: Vec2::ZERO,
            size: Vec2::new(100.0, 100.0),
            z: 0,
            texture: None,
            gallery_id: None,
            label: String::new(),
            selected: false,
        };
        doc.add(make("a"));
        doc.add(make("b"));
        let a = doc.items.iter().find(|i| i.id == "a").unwrap().z;
        let b = doc.items.iter().find(|i| i.id == "b").unwrap().z;
        assert!(b > a, "后加的要更大: a={a} b={b}");
    }
}

#[cfg(test)]
mod push_tests {
    use super::*;
    use eframe::egui::Vec2;

    #[test]
    fn push_payload_carries_count_and_sequence() {
        let mut doc = CanvasDoc::default();
        doc.add(CanvasItem {
            id: "a".to_owned(),
            kind: CanvasKind::Image,
            pos: Vec2::new(10.4, 20.6),
            size: Vec2::new(200.0, 150.0),
            z: 0,
            texture: None,
            gallery_id: Some("asset-1".to_owned()),
            label: "一只猫".to_owned(),
            selected: true,
        });
        let payload = push_payload(&doc, "native-1", 7);
        assert_eq!(payload["nodeCount"], 1);
        assert_eq!(payload["sequence"], 7);
        assert_eq!(payload["connected"], true);
        assert_eq!(payload["clientInstance"], "native-1");
        assert_eq!(payload["nodes"][0]["x"], 10);
        assert_eq!(payload["nodes"][0]["y"], 21);
        assert_eq!(payload["nodes"][0]["galleryId"], "asset-1");
        assert_eq!(payload["selection"]["count"], 1);
        assert_eq!(payload["selection"]["kinds"][0], "image");
        // 核心修复验证：必填 updatedAt（毫秒时间戳）与 RFC3339 辅助时间均存在且合法。
        let updated_at = payload["updatedAt"].as_i64().expect("updatedAt 必须是非负整数毫秒时间戳");
        assert!(updated_at > 1_700_000_000_000, "updatedAt 应当为合理当前毫秒值: {updated_at}");
        let iso = payload["updatedAtIso"].as_str().expect("updatedAtIso 应为字符串");
        assert_eq!(iso.len(), 20, "RFC3339 UTC 长度应为 20: {iso}");
        assert!(iso.ends_with('Z') && iso.as_bytes()[10] == b'T', "非法 RFC3339: {iso}");
    }

    #[test]
    fn validate_rejects_non_finite_coordinates() {
        let mut doc = CanvasDoc::default();
        doc.add(CanvasItem {
            id: "bad".to_owned(),
            kind: CanvasKind::Image,
            pos: Vec2::new(f32::NAN, 0.0),
            size: Vec2::new(10.0, 10.0),
            z: 0,
            texture: None,
            gallery_id: None,
            label: String::new(),
            selected: false,
        });
        assert!(validate_for_push(&doc).is_err());
    }

    #[test]
    fn rfc3339_utc_formatter_matches_known_dates() {
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        // 闰年 2024-02-29T12:34:56Z = 1709210096
        assert_eq!(format_rfc3339_utc(1_709_210_096), "2024-02-29T12:34:56Z");
    }

    #[test]
    fn push_payload_enforces_core_limits_and_deduplicates_selection_kinds() {
        let mut doc = CanvasDoc::default();
        for idx in 0..60 {
            let mut node = CanvasNode::shape(
                format!("s-{idx}"),
                DesignShape::GlassCard,
                [40, 44, 80, 200],
                [200, 210, 255, 120],
                vec2(idx as f32 * 10.0, 0.0),
                vec2(100.0, 80.0),
            );
            node.selected = true;
            doc.add_node(node);
        }
        doc.add_node(CanvasNode::sticker(
            "arrow-1",
            StickerKind::ArrowRight,
            [180, 200, 255, 255],
            vec2(10.0, 120.0),
            vec2(60.0, 40.0),
        ));
        let payload = doc.push_payload("native-desktop", 12);
        assert_eq!(payload["nodeCount"], 61);
        assert_eq!(payload["nodes"].as_array().unwrap().len(), CORE_MAX_NODES);
        // 选中 60 个 Shape，selection.kinds 必须去重为 ["geo"]（绝不超过 Core 的 8 种上限）。
        let kinds = payload["selection"]["kinds"].as_array().unwrap();
        assert_eq!(kinds.len(), 1);
        assert_eq!(kinds[0], "geo");
        assert_eq!(
            payload["selection"]["items"].as_array().unwrap().len(),
            CORE_MAX_SELECTION_ITEMS
        );
    }

    #[test]
    fn apply_remote_state_round_trips_canva_and_accepts_minimal_mcp_nodes() {
        let mut src = CanvasDoc::default();
        src.add_node(CanvasNode::frame(
            "f1",
            "主海报",
            FramePreset::Cover3x4,
            [20, 24, 54, 255],
            vec2(0.0, 0.0),
        ));
        src.add_node(
            CanvasNode::text(
                "t1",
                "月光画册",
                36.0,
                [245, 245, 255, 255],
                vec2(40.0, 80.0),
                vec2(300.0, 60.0),
            )
            .with_text_style(true, true)
            .with_opacity(0.85)
            .with_locked(true),
        );
        src.add_node(CanvasNode::sticker(
            "st1",
            StickerKind::Butterfly,
            [190, 170, 255, 240],
            vec2(420.0, 60.0),
            vec2(80.0, 70.0),
        ));
        let pushed = src.push_payload("native-desktop", 1);

        let mut dst = CanvasDoc::default();
        assert!(dst.apply_remote_state(&pushed), "首次应用远程状态应返回 true");
        assert_eq!(dst.items.len(), 3);
        let t1 = dst.get_node("t1").expect("应还原 t1");
        assert!(t1.locked);
        assert!((t1.opacity - 0.85).abs() < 1e-4);
        match t1.element {
            DesignElement::Text { content, font_size, align_center, bold, .. } => {
                assert_eq!(content, "月光画册");
                assert!((font_size - 36.0).abs() < 1e-4);
                assert!(align_center && bold);
            }
            other => panic!("期望 Text，收到 {other:?}"),
        }
        // 相同内容重复同步应返回 false，不产生多余撤销点。
        assert!(!dst.apply_remote_state(&pushed));

        // 模拟 MCP Agent 写入极简 Core 信封 JSON（不带 design 字段）。
        let mcp_payload = serde_json::json!({
            "data": {
                "nodes": [
                    {
                        "id": "ai-frame",
                        "kind": "frame",
                        "name": "AI 分镜 01",
                        "preset": "16:9",
                        "x": 0,
                        "y": 0,
                        "width": 1280,
                        "height": 720
                    },
                    {
                        "id": "ai-img",
                        "kind": "image",
                        "galleryId": "job-99:asset-88",
                        "x": 40,
                        "y": 40,
                        "width": 600,
                        "height": 400
                    },
                    {
                        "id": "ai-note",
                        "kind": "note",
                        "text": "AI 建议：此处转场淡入",
                        "x": 700,
                        "y": 40
                    }
                ]
            }
        });
        assert!(dst.apply_remote_state(&mcp_payload));
        assert_eq!(dst.items.len(), 3);
        let ai_img = dst.get_node("ai-img").unwrap();
        assert_eq!(
            ai_img.element,
            DesignElement::Image {
                job_id: "job-99".to_owned(),
                asset_id: "asset-88".to_owned(),
            }
        );
        // 坏载荷不会破坏当前画布。
        assert!(!dst.apply_remote_state(&serde_json::json!({"hello": "world"})));
        assert_eq!(dst.items.len(), 3);
    }
}

#[cfg(test)]
mod design_board_tests {
    use super::*;

    #[test]
    fn layer_z_order_duplicate_and_locked_delete_protection() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::shape(
            "n1",
            DesignShape::Rect,
            [40, 40, 80, 255],
            [200, 200, 255, 255],
            vec2(0.0, 0.0),
            vec2(100.0, 100.0),
        ));
        doc.add_node(CanvasNode::shape(
            "n2",
            DesignShape::Circle,
            [60, 60, 120, 255],
            [200, 200, 255, 255],
            vec2(20.0, 20.0),
            vec2(100.0, 100.0),
        ));
        doc.add_node(CanvasNode::note(
            "n3",
            "顶层便签",
            [50, 50, 90, 255],
            vec2(40.0, 40.0),
            vec2(120.0, 80.0),
        ));

        // 初始顺序 n1 < n2 < n3
        assert!(doc.bring_to_front("n1"));
        assert!(doc.get_node("n1").unwrap().z > doc.get_node("n3").unwrap().z);

        assert!(doc.send_to_back("n1"));
        assert!(doc.get_node("n1").unwrap().z < doc.get_node("n2").unwrap().z);

        assert!(doc.move_layer_up("n1"));
        assert!(doc.get_node("n1").unwrap().z > doc.get_node("n2").unwrap().z);
        assert!(doc.get_node("n1").unwrap().z < doc.get_node("n3").unwrap().z);

        assert!(doc.move_layer_down("n1"));
        assert!(doc.get_node("n1").unwrap().z < doc.get_node("n2").unwrap().z);

        // 复制选中项并验证偏移与新选区
        doc.select_only(Some("n2"));
        let dup_ids = doc.duplicate_selected();
        assert_eq!(dup_ids.len(), 1);
        let dup = doc.get_node(&dup_ids[0]).unwrap();
        assert!((dup.pos.x - 48.0).abs() < 0.01 && (dup.pos.y - 48.0).abs() < 0.01);
        assert_eq!(doc.selected_ids, dup_ids);

        // 锁定节点不能被 delete_selected 删除
        doc.set_locked("n3", true);
        doc.select_only(Some("n3"));
        doc.toggle_select(&dup_ids[0]);
        let removed = doc.delete_selected();
        assert_eq!(removed, 1, "只应删除未锁定的副本，不应删除锁定的 n3");
        assert!(doc.get_node("n3").is_some());
        assert!(doc.get_node(&dup_ids[0]).is_none());
    }

    #[test]
    fn resize_all_eight_handles_clamps_minimum_size_and_respects_lock() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::shape(
            "box",
            DesignShape::Rect,
            [30, 40, 80, 255],
            [200, 200, 255, 255],
            vec2(100.0, 100.0),
            vec2(200.0, 100.0),
        ));
        doc.select_only(Some("box"));

        // 命中测试：东南角控制点 (300, 200)
        let hit = doc.hit_resize_handle_world(vec2(300.0, 200.0), 6.0);
        assert_eq!(hit, Some(("box".to_owned(), ResizeHandle::SE)));

        // SE 放大
        doc.resize_node("box", ResizeHandle::SE, vec2(40.0, 20.0), false);
        let n = doc.get_node("box").unwrap();
        assert_eq!(n.pos, vec2(100.0, 100.0));
        assert_eq!(n.size, vec2(240.0, 120.0));

        // NW 缩得比最小尺寸还小 -> 必须夹紧到 24x24 且右下角锚定不动 (340, 220)
        doc.resize_node("box", ResizeHandle::NW, vec2(500.0, 500.0), false);
        let clamped = doc.get_node("box").unwrap();
        assert_eq!(clamped.size, vec2(MIN_NODE_SIZE, MIN_NODE_SIZE));
        assert!((clamped.pos.x + clamped.size.x - 340.0).abs() < 0.01);
        assert!((clamped.pos.y + clamped.size.y - 220.0).abs() < 0.01);

        // N / S / E / W / NE / SW 全方向检查
        doc.resize_node("box", ResizeHandle::E, vec2(76.0, 0.0), false);
        doc.resize_node("box", ResizeHandle::S, vec2(0.0, 76.0), false);
        assert_eq!(doc.get_node("box").unwrap().size, vec2(100.0, 100.0));

        doc.resize_node("box", ResizeHandle::N, vec2(0.0, -20.0), false);
        doc.resize_node("box", ResizeHandle::W, vec2(-20.0, 0.0), false);
        assert_eq!(doc.get_node("box").unwrap().size, vec2(120.0, 120.0));

        doc.resize_node("box", ResizeHandle::NE, vec2(10.0, -10.0), false);
        doc.resize_node("box", ResizeHandle::SW, vec2(-10.0, 10.0), false);
        assert_eq!(doc.get_node("box").unwrap().size, vec2(140.0, 140.0));

        // 锁定后不可缩放且不命中控制柄
        doc.set_locked("box", true);
        let before = doc.get_node("box").unwrap().size;
        assert!(doc.hit_resize_handle_world(vec2(340.0, 220.0), 10.0).is_none());
        doc.resize_node("box", ResizeHandle::SE, vec2(100.0, 100.0), false);
        assert_eq!(doc.get_node("box").unwrap().size, before);
    }

    #[test]
    fn smart_snap_guides_align_edges_and_centers_within_8px() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::shape(
            "anchor",
            DesignShape::Rect,
            [30, 40, 80, 255],
            [200, 200, 255, 255],
            vec2(100.0, 100.0),
            vec2(200.0, 100.0),
        ));
        doc.add_node(CanvasNode::shape(
            "mover",
            DesignShape::Rect,
            [50, 60, 120, 255],
            [200, 200, 255, 255],
            vec2(106.0, 250.0),
            vec2(120.0, 80.0),
        ));
        doc.select_only(Some("mover"));

        // 左边距离 anchor.left(100) 差 5px（<= 8px）-> 应吸附到 x = 100.0 并返回 Vertical 辅助线
        let guides = doc.move_selected_with_snap(vec2(-1.0, 0.0), true);
        let mover = doc.get_node("mover").unwrap();
        assert!((mover.pos.x - 100.0).abs() < 0.01, "应磁吸左对齐到 100.0，实际 {}", mover.pos.x);
        assert!(
            guides.iter().any(|g| g.axis == SnapAxis::Vertical && (g.coord - 100.0).abs() < 0.5),
            "应产生 x=100 垂直辅助线: {guides:?}"
        );

        // 隐藏参考节点后不应再触发磁吸
        doc.set_visible("anchor", false);
        let guides_hidden = doc.move_selected_with_snap(vec2(5.0, 0.0), true);
        assert!(guides_hidden.is_empty());
        assert!((doc.get_node("mover").unwrap().pos.x - 105.0).abs() < 0.01);
    }

    #[test]
    fn marquee_selection_and_group_drag() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::note("a", "A", [50, 50, 90, 255], vec2(0.0, 0.0), vec2(80.0, 80.0)));
        doc.add_node(CanvasNode::note("b", "B", [50, 50, 90, 255], vec2(120.0, 10.0), vec2(80.0, 80.0)));
        doc.add_node(
            CanvasNode::note("hidden", "H", [50, 50, 90, 255], vec2(50.0, 20.0), vec2(80.0, 80.0))
                .with_visible(false),
        );
        doc.add_node(CanvasNode::note("far", "F", [50, 50, 90, 255], vec2(800.0, 800.0), vec2(80.0, 80.0)));

        let picked = doc.select_in_rect(Rect::from_min_max(pos2(-10.0, -10.0), pos2(220.0, 120.0)), false);
        assert_eq!(picked, vec!["a".to_owned(), "b".to_owned()]);

        doc.move_selected_with_snap(vec2(30.0, 15.0), false);
        assert_eq!(doc.get_node("a").unwrap().pos, vec2(30.0, 15.0));
        assert_eq!(doc.get_node("b").unwrap().pos, vec2(150.0, 25.0));
        assert_eq!(doc.get_node("far").unwrap().pos, vec2(800.0, 800.0));
    }

    #[test]
    fn undo_redo_stack_restores_states_and_caps_at_40_steps() {
        let mut doc = CanvasDoc::default();
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());

        for i in 0..45 {
            doc.add_node(CanvasNode::note(
                format!("n-{i}"),
                format!("便签 {i}"),
                [40, 44, 80, 255],
                vec2(i as f32 * 10.0, 0.0),
                vec2(100.0, 60.0),
            ));
        }
        assert_eq!(doc.items.len(), 45);
        assert_eq!(doc.undo_len(), MAX_UNDO_STEPS, "撤销栈上限应为 40");

        assert!(doc.undo());
        assert_eq!(doc.items.len(), 44);
        assert!(doc.can_redo());

        assert!(doc.redo());
        assert_eq!(doc.items.len(), 45);
        assert!(!doc.can_redo());

        // 撤销后做新编辑应清空重做栈
        assert!(doc.undo());
        assert!(doc.can_redo());
        doc.add_node(CanvasNode::note(
            "branch",
            "分支",
            [40, 44, 80, 255],
            vec2(0.0, 200.0),
            vec2(100.0, 60.0),
        ));
        assert!(!doc.can_redo());
    }

    #[test]
    fn all_four_design_templates_create_valid_editable_layouts() {
        let mut doc = CanvasDoc::default();
        for tpl in DesignTemplate::ALL {
            let ids = doc.apply_template(tpl);
            assert!(ids.len() >= 8, "模板 {tpl:?} 节点数过少: {}", ids.len());
            assert!(doc.validate_for_push().is_ok(), "模板 {tpl:?} 推送校验未通过");
            let has_frame = doc.nodes().iter().any(|n| {
                matches!(n.element, DesignElement::Frame { preset, .. } if preset == tpl.preset())
            });
            assert!(has_frame, "模板 {tpl:?} 应包含对应预设画板");
        }
        // 套用模板记录了撤销栈，可撤销回上一套模板
        assert!(doc.can_undo());
        assert!(doc.undo());
        assert!(doc.items.iter().any(|i| i.id == "tpl-promo-frame"));
    }

    #[test]
    fn storyboard_image_sequence_sorts_in_left_to_right_top_to_bottom_order() {
        let mut doc = CanvasDoc::default();
        // 故意乱序添加 2×2 分镜，并模拟手工拖拽产生的 ±15px 垂直抖动
        doc.add_node(CanvasNode::frame("f4", "S04 · 尾韵", FramePreset::Widescreen16x9, [14, 16, 34, 255], vec2(1400.0, 910.0)));
        doc.add_node(CanvasNode::image("img4", "job-4", "asset-4", vec2(1440.0, 960.0), vec2(1200.0, 560.0)));

        doc.add_node(CanvasNode::frame("f2", "S02 · 近景", FramePreset::Widescreen16x9, [14, 16, 34, 255], vec2(1400.0, -12.0)));
        doc.add_node(CanvasNode::image("img2", "job-2", "asset-2", vec2(1440.0, 40.0), vec2(1200.0, 560.0)));

        doc.add_node(CanvasNode::frame("f3", "S03 · 转折", FramePreset::Widescreen16x9, [14, 16, 34, 255], vec2(0.0, 925.0)));
        doc.add_node(CanvasNode::image("img3", "job-3", "asset-3", vec2(40.0, 980.0), vec2(1200.0, 560.0)));

        doc.add_node(CanvasNode::frame("f1", "S01 · 开场", FramePreset::Widescreen16x9, [14, 16, 34, 255], vec2(0.0, 0.0)));
        doc.add_node(CanvasNode::image("img1", "job-1", "asset-1", vec2(40.0, 50.0), vec2(1200.0, 560.0)));

        // 隐藏的图片不应出现在分镜序列里
        doc.add_node(
            CanvasNode::image("img-hidden", "job-x", "asset-x", vec2(10.0, 10.0), vec2(100.0, 100.0))
                .with_visible(false),
        );

        let seq = doc.storyboard_image_sequence();
        assert_eq!(
            seq,
            vec![
                ("S01 · 开场".to_owned(), "job-1".to_owned(), "asset-1".to_owned()),
                ("S02 · 近景".to_owned(), "job-2".to_owned(), "asset-2".to_owned()),
                ("S03 · 转折".to_owned(), "job-3".to_owned(), "asset-3".to_owned()),
                ("S04 · 尾韵".to_owned(), "job-4".to_owned(), "asset-4".to_owned()),
            ]
        );
    }

    #[test]
    fn export_frame_png_rasterizes_and_decodes_real_png() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::frame(
            "poster",
            "测试画板",
            FramePreset::Square1x1,
            [20, 24, 52, 255],
            vec2(100.0, 100.0),
        ));
        // 缩小画板到 320x240 让单测光栅化极速完成同时完整验证全部元素
        doc.update_node("poster", |n| n.size = vec2(320.0, 240.0));

        doc.add_node(
            CanvasNode::image("hero", "job-a", "asset-a", vec2(120.0, 120.0), vec2(120.0, 120.0))
                .with_corner_radius(16.0)
                .with_opacity(0.95),
        );
        doc.add_node(CanvasNode::shape(
            "card",
            DesignShape::GlassCard,
            [70, 82, 160, 180],
            [230, 232, 255, 200],
            vec2(250.0, 120.0),
            vec2(150.0, 120.0),
        ));
        doc.add_node(CanvasNode::shape(
            "dot",
            DesignShape::Circle,
            [220, 140, 255, 220],
            [255, 255, 255, 180],
            vec2(260.0, 260.0),
            vec2(48.0, 48.0),
        ));
        doc.add_node(CanvasNode::sticker(
            "star",
            StickerKind::Sparkle4,
            [180, 220, 255, 255],
            vec2(330.0, 260.0),
            vec2(48.0, 48.0),
        ));
        doc.add_node(
            CanvasNode::text(
                "title",
                "S01 DEMO",
                18.0,
                [250, 250, 255, 255],
                vec2(120.0, 270.0),
                vec2(130.0, 40.0),
            )
            .with_text_style(true, true),
        );
        doc.add_node(CanvasNode::note(
            "memo",
            "NOTE 01",
            [60, 52, 98, 230],
            vec2(250.0, 190.0),
            vec2(140.0, 50.0),
        ));

        let temp_dir = std::env::temp_dir().join(format!("studio-canvas-export-{}", uuid::Uuid::new_v4()));
        let png_path = temp_dir.join("poster.png");

        let (w, h) = doc
            .export_frame_png(
                Some("poster"),
                |job, asset| {
                    if job == "job-a" && asset == "asset-a" {
                        Some(image::RgbaImage::from_pixel(64, 64, image::Rgba([240, 80, 120, 255])))
                    } else {
                        None
                    }
                },
                &png_path,
            )
            .expect("导出画板 PNG 应成功");

        assert_eq!((w, h), (320, 240));
        let bytes = std::fs::read(&png_path).expect("导出的 PNG 应存在");
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "应为合法 PNG 文件头");
        let decoded = image::load_from_memory(&bytes)
            .expect("导出的 PNG 应能被 image 解码")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (320, 240));

        // 核验关键区域像素确实被合成上去了：
        // (80, 80) 落在图片层 (20..140, 20..140) 内部 -> 应显著偏红粉 [240, 80, 120]
        let img_px = decoded.get_pixel(80, 80).0;
        assert!(img_px[0] > 180 && img_px[2] > 80, "图片层像素未合成: {img_px:?}");
        // (4, 4) 落在画板底色区 -> 应接近 [20, 24, 52, 255]
        let bg_px = decoded.get_pixel(4, 4).0;
        assert_eq!(bg_px, [20, 24, 52, 255]);

        // 也验证 frame_id = None 按全局可见节点包围盒导出，以及选中画板时优先导出选中画板
        let all_path = temp_dir.join("all.png");
        let (aw, ah) = doc
            .export_frame_png(None, |_, _| None, &all_path)
            .expect("全局包围盒导出应成功");
        assert_eq!((aw, ah), (320, 240));

        doc.select_only(Some("poster"));
        let sel_path = temp_dir.join("selected_frame.png");
        let (sw, sh) = doc
            .export_frame_png(None, |_, _| None, &sel_path)
            .expect("选中画板默认导出应成功");
        assert_eq!((sw, sh), (320, 240));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
