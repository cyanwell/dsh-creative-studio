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
/// 画布交互结果：调用方据此决定要不要把状态推给 Core。
#[derive(Default)]
pub struct CanvasResponse {
    /// 视口变了（平移/缩放/适应）。
    pub view_changed: bool,
    /// 节点被拖动过。
    pub moved: Option<String>,
    /// 选中项变了。
    pub selection_changed: bool,
}

/// 把整块画布画出来并处理交互。
///
/// 交互约定（与参考实现的 tldraw 一致到能用为止）：
/// - 滚轮缩放（以光标为锚点）
/// - 空白处拖拽 = 平移画布
/// - 节点上拖拽 = 移动节点
/// - 点节点 = 选中；点空白 = 取消选中
pub fn draw_canvas(
    ui: &mut egui::Ui,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    rect: Rect,
    // 按 asset id 取纹理：节点自己不解码图片，也不重复下载 ——
    // 图库已经下过一份，画布只是借用。
    resolve_texture: &dyn Fn(&str) -> Option<egui::TextureHandle>,
) -> CanvasResponse {
    let mut out = CanvasResponse::default();
    // 背景板
    ui.painter().rect_filled(rect, egui::CornerRadius::same(12), egui::Color32::from_rgba_unmultiplied(10, 12, 18, 170));
    draw_grid(ui, rect, view);

    let response = ui.interact(rect, ui.id().with("canvas_surface"), egui::Sense::click_and_drag());
    let origin = rect.min;

    // ---- 缩放 ----
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.01 {
            let anchor = ui.ctx().pointer_hover_pos().unwrap_or(rect.center());
            let factor = (1.0 + scroll * 0.0018).clamp(0.9, 1.1);
            view.zoom_at(origin, anchor, factor);
            out.view_changed = true;
        }
    }

    // ---- 命中测试（世界坐标，缩放后也准）----
    let pointer = ui.ctx().pointer_hover_pos();
    let hovered_id = pointer.and_then(|p| {
        if !rect.contains(p) { return None; }
        let world = view.to_world(origin, p);
        doc.items
            .iter()
            .filter(|item| item.rect().contains(world.to_pos2()))
            // 最上面那个优先。
            .max_by_key(|item| item.z)
            .map(|item| item.id.clone())
    });

    // ---- 拖拽 ----
    if response.dragged() {
        let delta = response.drag_delta() / view.zoom;
        match hovered_id.as_deref() {
            // 有节点：拖节点。
            Some(id) => {
                if let Some(item) = doc.items.iter_mut().find(|i| i.id == id) {
                    item.pos += delta;
                    out.moved = Some(id.to_owned());
                }
            }
            // 空白：平移画布。
            None => {
                view.offset -= delta;
                out.view_changed = true;
            }
        }
    }

    // ---- 点击选中 ----
    if response.clicked() {
        let target = pointer.and_then(|p| {
            let world = view.to_world(origin, p);
            doc.items
                .iter()
                .filter(|item| item.rect().contains(world.to_pos2()))
                .max_by_key(|item| item.z)
                .map(|item| item.id.clone())
        });
        for item in doc.items.iter_mut() {
            let want = target.as_deref() == Some(item.id.as_str());
            if item.selected != want {
                item.selected = want;
                out.selection_changed = true;
            }
        }
    }

    // ---- 绘制节点（按 z 升序，大的画在上面）----
    let mut order: Vec<usize> = (0..doc.items.len()).collect();
    order.sort_by_key(|&i| doc.items[i].z);
    for index in order {
        let item = &doc.items[index];
        let screen_min = view.to_screen(origin, item.pos);
        let screen_rect = Rect::from_min_size(screen_min, item.size * view.zoom);
        // 完全在视野外的节点直接跳过：画布可能有几千个节点。
        if !rect.intersects(screen_rect) {
            continue;
        }
        let hovered = hovered_id.as_deref() == Some(item.id.as_str());
        let painter = ui.painter().with_clip_rect(rect);
        match item.kind {
            CanvasKind::Image => {
                painter.rect_filled(screen_rect, egui::CornerRadius::same(8), egui::Color32::from_rgba_unmultiplied(20, 24, 34, 230));
                let resolved = item.texture.clone().or_else(|| item.gallery_id.as_deref().and_then(resolve_texture));
                if let Some(texture) = resolved.as_ref() {
                    painter.image(
                        texture.id(),
                        screen_rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                } else {
                    painter.text(screen_rect.center(), egui::Align2::CENTER_CENTER, "图片", egui::FontId::proportional(11.0), egui::Color32::from_rgba_unmultiplied(150, 160, 175, 200));
                }
            }
            CanvasKind::Text | CanvasKind::Note => {
                painter.rect_filled(screen_rect, egui::CornerRadius::same(6), egui::Color32::from_rgba_unmultiplied(32, 38, 50, 235));
                painter.text(
                    screen_rect.min + egui::vec2(8.0, 8.0),
                    egui::Align2::LEFT_TOP,
                    &item.label,
                    egui::FontId::proportional(12.0),
                    egui::Color32::from_rgb(210, 218, 230),
                );
            }
            _ => {
                painter.rect_filled(screen_rect, egui::CornerRadius::same(6), egui::Color32::from_rgba_unmultiplied(28, 32, 42, 220));
            }
        }
        let stroke = if item.selected {
            egui::Stroke::new(2.0, egui::Color32::from_rgb(63, 130, 240))
        } else if hovered {
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(63, 130, 240, 140))
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 26))
        };
        painter.rect_stroke(screen_rect, egui::CornerRadius::same(8), stroke, egui::StrokeKind::Inside);
    }
    out
}

/// 点阵背景：跟着视口走，暗示「这张画布是无限的」。
fn draw_grid(ui: &egui::Ui, rect: Rect, view: &Viewport) {
    let step = 40.0 * view.zoom;
    // 缩得太小时不画点，否则背景糊成一片。
    if step < 10.0 {
        return;
    }
    let painter = ui.painter().with_clip_rect(rect);
    let color = egui::Color32::from_rgba_unmultiplied(120, 135, 160, 26);
    let origin = rect.min;
    // 只画视野内的点。
    let start_x = (view.offset.x % 40.0) * view.zoom;
    let start_y = (view.offset.y % 40.0) * view.zoom;
    let mut y = rect.top() - start_y;
    while y < rect.bottom() {
        let mut x = rect.left() - start_x;
        while x < rect.right() {
            if y >= rect.top() && x >= rect.left() {
                painter.circle_filled(egui::pos2(x, y), 1.0, color);
            }
            x += step;
        }
        y += step;
    }
    let _ = origin;
}
/// 把画布转成 Core 的推送格式（`POST /api/v1/canvas/{session}/state`）。
///
/// 三条必须对上的约定：
/// - `clientInstance` 区分「同时挂着的多块画布」，我们自己只有一个实例。
/// - `sequence` 必须**单调递增**：Core 是靠它判断「这一推比上一推新」。
/// - `nodeCount` 是**总数**，`nodes` 允许被裁（Core 有上限）。
pub fn push_payload(doc: &CanvasDoc, client_instance: &str, sequence: u64) -> serde_json::Value {
    let nodes: Vec<serde_json::Value> = doc
        .items
        .iter()
        .map(|item| {
            let mut node = serde_json::json!({
                "kind": item.kind.as_str(),
                "x": item.pos.x.round() as i64,
                "y": item.pos.y.round() as i64,
                "width": item.size.x.round() as i64,
                "height": item.size.y.round() as i64,
                "z": item.z,
            });
            if let Some(gallery_id) = item.gallery_id.as_ref() {
                node["galleryId"] = serde_json::Value::String(gallery_id.clone());
            }
            if !item.label.is_empty() {
                // 提示词预览：Core 那边上限 120 字符，这里先截到 200 让它自己再裁。
                let trimmed: String = item.label.chars().take(200).collect();
                node["text"] = serde_json::Value::String(trimmed);
            }
            node
        })
        .collect();
    let selection: Vec<&CanvasItem> = doc.items.iter().filter(|i| i.selected).collect();
    let mut payload = serde_json::json!({
        "clientInstance": client_instance,
        "connected": true,
        "nodeCount": doc.items.len(),
        "nodes": nodes,
        "sequence": sequence,
    });
    if !selection.is_empty() {
        payload["selection"] = serde_json::json!({
            "count": selection.len(),
            "kinds": selection.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(),
        });
    }
    payload
}

/// 推送前的轻量校验：Core 会拒掉非法值，但在本地先挡一次，
/// 错误信息能直接指到是哪个节点，而不是 Core 回一句「第 3 个节点 x 不是有限数」。
pub fn validate_for_push(doc: &CanvasDoc) -> Result<(), String> {
    for item in &doc.items {
        if !item.pos.x.is_finite() || !item.pos.y.is_finite() {
            return Err(format!("节点 {} 的坐标不是有限数", item.id));
        }
        if !item.size.x.is_finite() || !item.size.y.is_finite() || item.size.x <= 0.0 || item.size.y <= 0.0 {
            return Err(format!("节点 {} 的尺寸非法", item.id));
        }
    }
    Ok(())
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
        // 坐标四舍五入：Core 那边存整数。
        assert_eq!(payload["nodes"][0]["x"], 10);
        assert_eq!(payload["nodes"][0]["y"], 21);
        assert_eq!(payload["nodes"][0]["galleryId"], "asset-1");
        // 选中项要有 count 与 kinds。
        assert_eq!(payload["selection"]["count"], 1);
        assert_eq!(payload["selection"]["kinds"][0], "image");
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
}
