//! 原生无限画布。
//!
//! 参考实现里的画布是浏览器里的 tldraw；我们的原生应用没有那层，
//! 所以这里**自己就是源头** —— 节点在这里摆放、拖动、缩放，然后推给 Core。
//!
//! 三条设计约束（都是踩过的）：
//!
//! 1. **视口只做一次变换**。世界坐标 → 屏幕坐标只在 `Viewport::to_screen` 里发生，
//!    别在每个绘制点各算一遍 —— 那种写法一旦缩放变了，总有一两处忘记跟上。
//! 2. **缩放以光标为锚点**。不这么做，放大之后内容会「跑掉」，用户一直找不到刚才看的地方。
//! 3. **命中测试用世界坐标**。用屏幕坐标算，缩放后点不准。

use eframe::egui;
use eframe::egui::{Pos2, Rect, Vec2};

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

pub const MIN_ZOOM: f32 = 0.15;
pub const MAX_ZOOM: f32 = 4.0;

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
        let avail = Vec2::new((screen.width() - margin * 2.0).max(1.0), (screen.height() - margin * 2.0).max(1.0));
        let size = content.size();
        let zoom = (avail.x / size.x.max(1.0)).min(avail.y / size.y.max(1.0)).clamp(MIN_ZOOM, MAX_ZOOM);
        self.zoom = zoom;
        // 让内容中心对齐屏幕中心。
        let center = content.center().to_vec2();
        self.offset = center - screen.size() / 2.0 / zoom;
    }
}

/// 画布上的一个节点。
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
    /// 文本预览（文字/便签节点，或图片节点的提示词）。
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
}

impl CanvasKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Text => "text",
            Self::Note => "note",
            Self::Draw => "draw",
            Self::Frame => "frame",
            Self::Other => "other",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "image" => Self::Image,
            "text" => Self::Text,
            "note" => Self::Note,
            "draw" => Self::Draw,
            "frame" => Self::Frame,
            _ => Self::Other,
        }
    }
}

impl std::fmt::Debug for CanvasItem {
    // TextureHandle 没有实现 Debug，而这里只需要「有没有纹理」这一条信息。
    // 手写一个而不是给整个结构去掉 Debug：调试画布时能直接 println 出节点列表很有用。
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

/// 一整块画布。
#[derive(Clone, Debug, Default)]
pub struct CanvasDoc {
    pub items: Vec<CanvasItem>,
    /// 递增的 z 计数，保证新拖进来的永远在最上面。
    next_z: i64,
}

impl CanvasDoc {
    pub fn add(&mut self, mut item: CanvasItem) -> String {
        self.next_z += 1;
        item.z = self.next_z;
        let id = item.id.clone();
        self.items.push(item);
        id
    }
}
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
        // ★ 画布最重要的性质：放大时光标下那个点不能动。
        //   不做这一步，用户放大后会觉得内容「跑掉了」，一直在找回它。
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
        for _ in 0..50 { vp.zoom_at(origin(), pos2(10.0, 10.0), 2.0); }
        assert!(vp.zoom <= MAX_ZOOM + 1e-4, "zoom={}", vp.zoom);
        for _ in 0..400 { vp.zoom_at(origin(), pos2(10.0, 10.0), 0.5); }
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
        assert!(br.x <= screen.width() + 1.0 && br.y <= screen.height() + 1.0, "右下角跑出去了: {br:?}");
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