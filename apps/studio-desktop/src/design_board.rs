//! 月光液态玻璃风格「可画式设计画板 / 分镜故事板」独立桌面端 UI 模块。
//!
//! 本模块与 `app.rs` 零耦合：只依赖 `crate::canvas` 与 `crate::theme`，
//! 通过 `DesignBoardAction` 将需要走 Core HTTP / 文件落盘 / 跳转视频工坊的动作回传给宿主。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Color32, CornerRadius, FontId, Key, Margin, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2, pos2, vec2,
};

use crate::canvas::{
    self, CanvasDoc, CanvasNode, DesignElement, DesignShape, DesignTemplate, FramePreset,
    StickerKind, Viewport,
};
use crate::theme;

// ─────────────────────────────── 公开接口 ───────────────────────────────

/// 左栏面板切换页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DesignLeftTab {
    #[default]
    Templates,
    Elements,
    Gallery,
}

impl DesignLeftTab {
    pub const ALL: [Self; 3] = [Self::Templates, Self::Elements, Self::Gallery];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Templates => "模板",
            Self::Elements => "元素",
            Self::Gallery => "图库",
        }
    }
}

/// 传入设计画板的图库缩略图只读视图。
pub struct DesignGalleryThumb<'a> {
    pub job_id: &'a str,
    pub asset_id: &'a str,
    pub label: &'a str,
    pub texture: Option<&'a egui::TextureHandle>,
}

/// 设计画板回传给宿主 `app.rs` 执行的外部动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesignBoardAction {
    CanvasEdited,
    RequestCanvasTextures {
        keys: Vec<(String, String)>,
    },
    PushCanvasToCore,
    PullCanvasFromCore,
    ExportPng {
        frame_id: Option<String>,
        destination: PathBuf,
    },
    SendStoryboardToVideo {
        items: Vec<(String, String, String)>,
    },
    PlaceGalleryImage {
        job_id: String,
        asset_id: String,
        label: String,
    },
    /// 一键将当前画板渲染为高清 PNG 收录进作品图库。
    ExportToGallery {
        title: String,
        width: u32,
        height: u32,
    },
    /// 一键将当前画板渲染为素材卡片直接加入视频工坊时间轴。
    SendToVideo {
        title: String,
        width: u32,
        height: u32,
    },
}

/// 设计画板持久化 UI 状态（全部字段公开，便于宿主初始化与读写提示）。
#[derive(Clone, Debug)]
pub struct DesignBoardState {
    pub left_tab: DesignLeftTab,
    pub status_note: String,
    pub selected_frame_id: Option<String>,
    pub export_preset: FramePreset,
    pub last_stage_rect: Option<Rect>,
}

impl Default for DesignBoardState {
    fn default() -> Self {
        Self {
            left_tab: DesignLeftTab::Templates,
            status_note: String::new(),
            selected_frame_id: None,
            export_preset: FramePreset::Widescreen16x9,
            last_stage_rect: None,
        }
    }
}

// ─────────────────────────────── 内部配色预设与辅助 ───────────────────────────────

const TEXT_COLOR_SWATCHES: [(&str, [u8; 4]); 8] = [
    ("珍珠白", [246, 244, 255, 255]),
    ("淡薰衣草", [206, 194, 255, 255]),
    ("长春花蓝", [142, 166, 255, 255]),
    ("翡翠青", [110, 224, 190, 255]),
    ("星光金", [244, 210, 134, 255]),
    ("樱月粉", [255, 166, 196, 255]),
    ("月灰紫", [169, 166, 207, 255]),
    ("深墨蓝", [22, 24, 48, 255]),
];

const SHAPE_FILL_SWATCHES: [(&str, [u8; 4]); 8] = [
    ("琉璃深靛", [42, 46, 92, 175]),
    ("月光半透", [74, 78, 138, 155]),
    ("长春花蓝", [118, 144, 250, 215]),
    ("星海薰紫", [152, 124, 238, 215]),
    ("翡翠清辉", [76, 186, 158, 200]),
    ("暖金微光", [218, 172, 98, 205]),
    ("玄青暗底", [18, 20, 42, 225]),
    ("透明无填", [0, 0, 0, 0]),
];

const SHAPE_STROKE_SWATCHES: [(&str, [u8; 4]); 6] = [
    ("珠光白边", [232, 228, 255, 140]),
    ("长春花蓝", [142, 166, 255, 210]),
    ("薰衣草紫", [185, 164, 245, 210]),
    ("翡翠微光", [110, 224, 190, 200]),
    ("星光暖金", [240, 200, 120, 200]),
    ("无描边", [0, 0, 0, 0]),
];

const FRAME_BG_SWATCHES: [(&str, [u8; 4]); 6] = [
    ("玄青夜空", [16, 18, 44, 255]),
    ("深海靛蓝", [14, 24, 56, 255]),
    ("星幕暗紫", [28, 18, 54, 255]),
    ("暗房墨黑", [12, 14, 24, 255]),
    ("月白宣纸", [242, 240, 250, 255]),
    ("雾灰琉璃", [34, 38, 60, 255]),
];

const NOTE_COLOR_SWATCHES: [(&str, [u8; 4]); 6] = [
    ("靛紫便签", [52, 46, 86, 238]),
    ("海蓝便签", [34, 52, 92, 238]),
    ("松青便签", [30, 66, 68, 238]),
    ("琥珀便签", [82, 66, 38, 238]),
    ("绛梅便签", [78, 42, 68, 238]),
    ("墨灰便签", [38, 40, 56, 238]),
];

fn next_node_id(prefix: &str) -> String {
    let raw = uuid::Uuid::new_v4().to_string();
    let short: String = raw.chars().take(8).collect();
    format!("{prefix}-{short}")
}

/// 计算当前视口正中央的世界坐标，用来放置新建元素。
pub fn viewport_center_world(view: &Viewport, stage_rect: Option<Rect>) -> Vec2 {
    if let Some(rect) = stage_rect {
        view.to_world(rect.min, rect.center())
    } else {
        view.offset + vec2(480.0, 320.0) / view.zoom.max(0.15)
    }
}

/// 软件光栅化导出允许的最小单边像素。
pub const BOARD_RENDER_MIN_EDGE: u32 = 256;
/// 软件光栅化导出允许的最大单边像素。
pub const BOARD_RENDER_MAX_EDGE: u32 = 2048;

/// 将输出分辨率安全钳位在 `[256..=2048]` 范围内。
pub fn clamp_board_render_size(width: u32, height: u32) -> (u32, u32) {
    (
        width.clamp(BOARD_RENDER_MIN_EDGE, BOARD_RENDER_MAX_EDGE),
        height.clamp(BOARD_RENDER_MIN_EDGE, BOARD_RENDER_MAX_EDGE),
    )
}

/// 决定导出 PNG 时要使用的目标画板 ID：优先使用已选且仍存在的画板，否则取当前选中画板。
pub fn resolve_export_frame_id(state: &DesignBoardState, doc: &CanvasDoc) -> Option<String> {
    if let Some(fid) = state.selected_frame_id.as_deref() {
        if doc
            .frames()
            .iter()
            .any(|f| f.id == fid && doc.is_visible(&f.id))
        {
            return Some(fid.to_owned());
        }
    }
    doc.selected_node().and_then(|n| {
        matches!(n.element, DesignElement::Frame { .. }).then_some(n.id)
    })
}

/// 依据当前设计画板状态与文档内容，推导一键「送入图库 / 送入视频」使用的标题与高清偶数尺寸（钳位在 `[256..=2048]`）。
pub fn resolve_board_render_target(state: &DesignBoardState, doc: &CanvasDoc) -> (String, u32, u32) {
    let target_frame = resolve_export_frame_id(state, doc)
        .and_then(|id| doc.get_node(&id))
        .or_else(|| {
            let visible_frames: Vec<CanvasNode> = doc
                .frames()
                .into_iter()
                .filter(|f| f.visible)
                .collect();
            (visible_frames.len() == 1).then(|| visible_frames[0].clone())
        });

    let title = target_frame
        .as_ref()
        .and_then(|frame| {
            let trimmed = frame.label.trim();
            (!trimmed.is_empty()).then(|| truncate_chars(trimmed, 32))
        })
        .or_else(|| {
            doc.nodes()
                .into_iter()
                .filter(|n| n.visible)
                .filter_map(|n| match n.element {
                    DesignElement::Text {
                        content,
                        font_size,
                        ..
                    } => {
                        let first_line = content
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .map(|line| truncate_chars(line, 24))?;
                        Some((font_size, first_line))
                    }
                    _ => None,
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, text)| text)
        })
        .unwrap_or_else(|| "月光设计画板作品".to_owned());

    let raw_size = target_frame
        .as_ref()
        .map(|f| f.size)
        .or_else(|| doc.content_rect().map(|r| r.size()))
        .unwrap_or_else(|| state.export_preset.size());

    let raw_w = raw_size.x.max(1.0_f32);
    let raw_h = raw_size.y.max(1.0_f32);
    let long_edge = raw_w.max(raw_h);
    let scale = if long_edge > BOARD_RENDER_MAX_EDGE as f32 {
        BOARD_RENDER_MAX_EDGE as f32 / long_edge
    } else if long_edge < 720.0_f32 {
        1024.0_f32 / long_edge
    } else {
        1.0_f32
    };

    let (clamped_w, clamped_h) = clamp_board_render_size(
        (raw_w * scale).round().max(1.0_f32) as u32,
        (raw_h * scale).round().max(1.0_f32) as u32,
    );
    // 偶数对齐（256..=2048 范围内保持不越界），兼顾视频工坊时间轴编码兼容性
    let even_w = (clamped_w & !1).max(BOARD_RENDER_MIN_EDGE);
    let even_h = (clamped_h & !1).max(BOARD_RENDER_MIN_EDGE);
    (title, even_w, even_h)
}

/// 向画布中心放置一个新节点并自动设为当前唯一选中项。
pub fn spawn_centered_node(
    doc: &mut CanvasDoc,
    view: &Viewport,
    stage_rect: Option<Rect>,
    mut node: CanvasNode,
) -> String {
    let center = viewport_center_world(view, stage_rect);
    let jitter = ((doc.items.len() % 5) as f32) * 14.0;
    node.pos = vec2(
        center.x - node.size.x * 0.5 + jitter,
        center.y - node.size.y * 0.5 + jitter,
    );
    let id = doc.add_node(node);
    doc.select_only(Some(&id));
    id
}

fn make_default_frame(preset: FramePreset) -> CanvasNode {
    CanvasNode::frame(
        next_node_id("frame"),
        format!("画板 {}", preset.as_str()),
        preset,
        [18, 20, 48, 255],
        Vec2::ZERO,
    )
}

fn make_default_text(title: &str, font_size: f32, bold: bool, align_center: bool) -> CanvasNode {
    CanvasNode::text(
        next_node_id("text"),
        title,
        font_size,
        [246, 244, 255, 255],
        Vec2::ZERO,
        vec2(360.0, (font_size * 2.2).max(56.0)),
    )
    .with_text_style(align_center, bold)
}

fn make_default_shape(shape: DesignShape) -> CanvasNode {
    let (fill, stroke, size) = match shape {
        DesignShape::Rect => ([44, 48, 92, 180], [218, 214, 255, 130], vec2(260.0, 160.0)),
        DesignShape::Circle => ([132, 152, 255, 76], [214, 222, 255, 110], vec2(220.0, 220.0)),
        DesignShape::Pill => ([118, 142, 248, 220], [240, 240, 255, 155], vec2(200.0, 52.0)),
        DesignShape::GlassCard => ([46, 48, 92, 168], [232, 228, 255, 136], vec2(340.0, 210.0)),
        DesignShape::Divider => ([185, 168, 255, 210], [185, 168, 255, 210], vec2(360.0, 24.0)),
    };
    CanvasNode::shape(next_node_id("shape"), shape, fill, stroke, Vec2::ZERO, size)
}

fn make_default_sticker(kind: StickerKind) -> CanvasNode {
    let tint = match kind {
        StickerKind::Sparkle4 => [168, 196, 255, 245],
        StickerKind::CrescentMoon => [236, 224, 255, 245],
        StickerKind::Butterfly => [196, 174, 255, 240],
        StickerKind::FilmBadge => [142, 174, 255, 240],
        StickerKind::ArrowRight => [110, 224, 190, 240],
    };
    let size = match kind {
        StickerKind::Butterfly => vec2(96.0, 80.0),
        StickerKind::ArrowRight => vec2(104.0, 68.0),
        _ => vec2(74.0, 74.0),
    };
    CanvasNode::sticker(next_node_id("sticker"), kind, tint, Vec2::ZERO, size)
}

fn make_default_note() -> CanvasNode {
    CanvasNode::note(
        next_node_id("note"),
        "分镜脚本：输入景别、运镜方向与光影备注",
        [52, 46, 86, 236],
        Vec2::ZERO,
        vec2(280.0, 150.0),
    )
}

// ─────────────────────────────── 主绘制入口 ───────────────────────────────

/// 绘制完整「可画式设计画板 / 分镜故事板」三栏工作台并返回需宿主处理的外部动作。
pub fn draw_design_board(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    gallery: &[DesignGalleryThumb<'_>],
    canvas_textures: &HashMap<String, egui::TextureHandle>,
    canvas_digest: &str,
) -> Vec<DesignBoardAction> {
    let mut actions = Vec::new();
    let mut edited = false;

    let stage_mem_id = ui.id().with("design_board_last_stage_rect");
    let digest_mem_id = ui.id().with("design_board_show_digest");
    let last_stage_rect: Option<Rect> = state
        .last_stage_rect
        .or_else(|| ui.ctx().data(|d| d.get_temp(stage_mem_id)));
    let mut show_digest: bool = ui.ctx().data(|d| d.get_temp(digest_mem_id)).unwrap_or(false);

    // 1. 键盘快捷键（未聚焦文本输入框时生效）
    if !ui.ctx().wants_keyboard_input() {
        let (undo_pressed, redo_pressed, delete_pressed, dup_pressed) = ui.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            (
                cmd && !shift && i.key_pressed(Key::Z),
                (cmd && i.key_pressed(Key::Y)) || (cmd && shift && i.key_pressed(Key::Z)),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                cmd && i.key_pressed(Key::D),
            )
        });
        if undo_pressed && doc.undo() {
            edited = true;
            state.status_note = format!("已撤销一步（剩余可撤销 {} 步）", doc.undo_len());
        } else if redo_pressed && doc.redo() {
            edited = true;
            state.status_note = format!("已重做一步（剩余可重做 {} 步）", doc.redo_len());
        } else if delete_pressed {
            let removed = doc.delete_selected();
            if removed > 0 {
                edited = true;
                state.status_note = format!("已删除 {removed} 个节点（Ctrl+Z 可恢复）");
            }
        } else if dup_pressed {
            let clones = doc.duplicate_selected();
            if !clones.is_empty() {
                edited = true;
                state.status_note = format!("已复制 {} 个节点", clones.len());
            }
        }
    }

    // 2. 顶部工具栏（Moonlight Glass 紧凑横条）
    draw_top_toolbar(
        ui,
        state,
        doc,
        view,
        last_stage_rect,
        &mut edited,
        &mut actions,
    );

    // 轻量状态提醒条
    if !state.status_note.is_empty() {
        ui.add_space(4.0);
        let mut clear_note = false;
        theme::glass_sunken()
            .inner_margin(Margin::symmetric(12, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (sr, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    theme::sparkle(ui.painter(), sr.center(), 4.5, theme::LAVENDER);
                    ui.label(
                        RichText::new(&state.status_note)
                            .size(theme::text::CAPTION)
                            .color(theme::DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("收起").size(theme::text::MICRO).color(theme::FAINT),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            clear_note = true;
                        }
                    });
                });
            });
        if clear_note {
            state.status_note.clear();
        }
    }

    ui.add_space(8.0);

    // 3. 三栏主布局：左 236px | 中 1fr | 右 268px
    let total_w = ui.available_width();
    let total_h = ui.available_height().max(420.0);
    let gap = 10.0_f32;
    let left_w = 236.0_f32.min((total_w * 0.24).max(196.0));
    let right_w = 268.0_f32.min((total_w * 0.26).max(220.0));
    let center_w = (total_w - left_w - right_w - gap * 2.0).max(260.0);

    let mut measured_stage_rect = last_stage_rect;

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // ── 左栏：模板 / 元素 / 图库 ──
        ui.allocate_ui_with_layout(
            vec2(left_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_left_sidebar(
                    ui,
                    state,
                    doc,
                    view,
                    gallery,
                    last_stage_rect,
                    total_h,
                    &mut edited,
                    &mut actions,
                );
            },
        );

        // ── 中栏：无限画布舞台 ──
        ui.allocate_ui_with_layout(
            vec2(center_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                measured_stage_rect = Some(draw_center_stage(
                    ui,
                    doc,
                    view,
                    gallery,
                    canvas_textures,
                    canvas_digest,
                    total_h,
                    &mut show_digest,
                    &mut edited,
                    &mut actions,
                ));
            },
        );

        // ── 右栏：图层栈与属性检视器 ──
        ui.allocate_ui_with_layout(
            vec2(right_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_right_inspector(ui, state, doc, gallery, total_h, &mut edited);
            },
        );
    });

    if let Some(rect) = measured_stage_rect {
        if rect.width() > 20.0 && rect.height() > 20.0 {
            state.last_stage_rect = Some(rect);
            ui.ctx().data_mut(|d| d.insert_temp(stage_mem_id, rect));
        }
    }
    ui.ctx()
        .data_mut(|d| d.insert_temp(digest_mem_id, show_digest));

    if edited {
        actions.push(DesignBoardAction::CanvasEdited);
    }

    actions
}

// ─────────────────────────────── 顶部工具栏 ───────────────────────────────

#[allow(clippy::too_many_arguments)]
fn draw_top_toolbar(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    stage_rect: Option<Rect>,
    edited: &mut bool,
    actions: &mut Vec<DesignBoardAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);

                // 左侧徽标与历史/视口控制
                let (sr, _) = ui.allocate_exact_size(vec2(14.0, 24.0), Sense::hover());
                theme::sparkle(ui.painter(), sr.center(), 5.5, theme::LAVENDER);
                ui.label(
                    RichText::new("画板")
                        .size(theme::text::BODY)
                        .strong()
                        .color(theme::INK),
                );
                ui.separator();

                let undo_label = if doc.can_undo() {
                    format!("撤销{}", doc.undo_len())
                } else {
                    "撤销".to_owned()
                };
                if ui
                    .add_enabled(
                        doc.can_undo(),
                        egui::Button::new(
                            RichText::new(undo_label)
                                .size(theme::text::MICRO)
                                .color(if doc.can_undo() { theme::INK } else { theme::FAINT }),
                        ),
                    )
                    .on_hover_text("撤销上一步（Ctrl+Z）")
                    .clicked()
                    && doc.undo()
                {
                    *edited = true;
                    state.status_note = "已撤销上一步".to_owned();
                }

                let redo_label = if doc.can_redo() {
                    format!("重做{}", doc.redo_len())
                } else {
                    "重做".to_owned()
                };
                if ui
                    .add_enabled(
                        doc.can_redo(),
                        egui::Button::new(
                            RichText::new(redo_label)
                                .size(theme::text::MICRO)
                                .color(if doc.can_redo() { theme::INK } else { theme::FAINT }),
                        ),
                    )
                    .on_hover_text("重做（Ctrl+Y）")
                    .clicked()
                    && doc.redo()
                {
                    *edited = true;
                    state.status_note = "已重做上一步".to_owned();
                }

                if theme::pill_button(ui, "适应", false, vec2(40.0, 26.0))
                    .on_hover_text("缩放画布以完整适应视口")
                    .clicked()
                {
                    if let Some(rect) = stage_rect {
                        view.fit(rect, doc.content_rect());
                    } else {
                        view.offset = Vec2::ZERO;
                        view.zoom = 1.0;
                    }
                }

                let zoom_pct = (view.zoom * 100.0).round() as i32;
                if theme::pill_button(ui, &format!("{zoom_pct}%"), false, vec2(42.0, 26.0))
                    .on_hover_text("点击重置缩放至 100%")
                    .clicked()
                {
                    view.zoom = 1.0;
                }

                if theme::pill_button(ui, "清空", false, vec2(40.0, 26.0))
                    .on_hover_text("清空画布（支持 Ctrl+Z 撤销）")
                    .clicked()
                {
                    if !doc.items.is_empty() {
                        *edited = true;
                    }
                    doc.clear();
                    state.selected_frame_id = None;
                    state.status_note = "已清空画布（按 Ctrl+Z 可撤销）".to_owned();
                }

                ui.separator();

                // 中间快捷新建元素胶囊
                if theme::pill_button(ui, "+画板", false, vec2(46.0, 26.0))
                    .on_hover_text("添加空白画板")
                    .clicked()
                {
                    let id = spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_frame(state.export_preset),
                    );
                    state.selected_frame_id = Some(id);
                    *edited = true;
                    state.status_note =
                        format!("已添加 {} 画板", state.export_preset.as_str());
                }
                if theme::pill_button(ui, "+文字", false, vec2(46.0, 26.0))
                    .on_hover_text("添加文字图层")
                    .clicked()
                {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_text("月光标题文字", 32.0, true, false),
                    );
                    *edited = true;
                    state.status_note = "已添加文字图层".to_owned();
                }
                if theme::pill_button(ui, "+形状", false, vec2(46.0, 26.0))
                    .on_hover_text("添加琉璃卡片形状")
                    .clicked()
                {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_shape(DesignShape::GlassCard),
                    );
                    *edited = true;
                    state.status_note = "已添加琉璃卡片形状".to_owned();
                }
                if theme::pill_button(ui, "+贴纸", false, vec2(46.0, 26.0))
                    .on_hover_text("添加月光星芒贴纸")
                    .clicked()
                {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_sticker(StickerKind::Sparkle4),
                    );
                    *edited = true;
                    state.status_note = "已添加月光星芒贴纸".to_owned();
                }
                if theme::pill_button(ui, "+便签", false, vec2(46.0, 26.0))
                    .on_hover_text("添加分镜脚本便签")
                    .clicked()
                {
                    spawn_centered_node(doc, view, stage_rect, make_default_note());
                    *edited = true;
                    state.status_note = "已添加分镜脚本便签".to_owned();
                }

                ui.separator();

                // 右侧协同与输出操作
                if theme::pill_button(ui, "同步", false, vec2(42.0, 26.0))
                    .on_hover_text("同步 Agent：将当前画布结构实时推送给 Core / MCP Agent")
                    .clicked()
                {
                    actions.push(DesignBoardAction::PushCanvasToCore);
                    state.status_note = "正在将画布同步给 Agent…".to_owned();
                }

                if theme::pill_button(ui, "拉取", false, vec2(42.0, 26.0))
                    .on_hover_text("拉取设计：从 Core 拉取 Agent 刚刚排好的最新画布方案")
                    .clicked()
                {
                    actions.push(DesignBoardAction::PullCanvasFromCore);
                    state.status_note = "正在拉取 Agent 最新设计…".to_owned();
                }

                let storyboard_seq = doc.storyboard_image_sequence();
                let sb_label = if storyboard_seq.is_empty() {
                    "分镜".to_owned()
                } else {
                    format!("分镜({})", storyboard_seq.len())
                };
                if theme::pill_button(
                    ui,
                    &sb_label,
                    !storyboard_seq.is_empty(),
                    vec2(48.0_f32, 26.0_f32),
                )
                .on_hover_text("分镜序列：按从上到下、从左到右镜号顺序把画布分镜图批量送入视频时间线")
                .clicked()
                {
                    if storyboard_seq.is_empty() {
                        state.status_note =
                            "画布中尚无关联图库作品的图片节点，请先从左栏「图库」放入分镜画面"
                                .to_owned();
                    } else {
                        let count = storyboard_seq.len();
                        actions.push(DesignBoardAction::SendStoryboardToVideo {
                            items: storyboard_seq,
                        });
                        state.status_note = format!("已提取 {count} 个分镜镜头送往视频时间线");
                    }
                }

                let has_visible = doc.items.iter().any(|item| doc.is_visible(&item.id));
                if moonlight_glass_capsule_button(
                    ui,
                    "送入图库",
                    theme::ACCENT,
                    has_visible,
                    vec2(68.0_f32, 26.0_f32),
                )
                .on_hover_text("将当前画板一键渲染为高清 PNG 收录进作品图库")
                .clicked()
                {
                    if !has_visible {
                        state.status_note =
                            "画布暂无可见图层，请先选择模板或添加设计元素后再送入图库".to_owned();
                    } else {
                        let (title, width, height) = resolve_board_render_target(state, doc);
                        state.status_note = format!(
                            "正在将「{title}」（{width}×{height}）一键渲染并收录进作品图库…"
                        );
                        actions.push(DesignBoardAction::ExportToGallery {
                            title,
                            width,
                            height,
                        });
                    }
                }

                if moonlight_glass_capsule_button(
                    ui,
                    "送入视频",
                    theme::OK,
                    has_visible,
                    vec2(68.0_f32, 26.0_f32),
                )
                .on_hover_text("将当前画板一键渲染为素材卡片直接加入视频工坊时间轴")
                .clicked()
                {
                    if !has_visible {
                        state.status_note =
                            "画布暂无可见图层，请先选择模板或添加元素后再送入视频工坊".to_owned();
                    } else {
                        let (title, width, height) = resolve_board_render_target(state, doc);
                        state.status_note = format!(
                            "正在将「{title}」（{width}×{height}）渲染为素材卡片送入视频工坊时间轴…"
                        );
                        actions.push(DesignBoardAction::SendToVideo {
                            title,
                            width,
                            height,
                        });
                    }
                }

                let can_export = has_visible;
                if theme::primary_button(ui, "导出 PNG", can_export, vec2(74.0_f32, 26.0_f32))
                    .on_hover_text("将目标画板或当前画布光栅化导出为无损 PNG 图像")
                    .clicked()
                {
                    let target_frame = resolve_export_frame_id(state, doc);
                    if let Some(destination) = rfd::FileDialog::new()
                        .add_filter("PNG 图像", &["png"])
                        .set_file_name("moonlight-design.png")
                        .save_file()
                    {
                        actions.push(DesignBoardAction::ExportPng {
                            frame_id: target_frame,
                            destination,
                        });
                        state.status_note = "正在光栅化导出高清 PNG…".to_owned();
                    }
                }
            });
        });
    theme::refract_after(ui, inner.response.rect);
}

/// 精致月光液态玻璃胶囊操作按钮（用于「送入图库 / 送入视频」等一键流转动作）。
fn moonlight_glass_capsule_button(
    ui: &mut egui::Ui,
    label: &str,
    accent: Color32,
    active: bool,
    min_size: Vec2,
) -> egui::Response {
    let text_color = if active { theme::INK } else { theme::FAINT };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::CAPTION),
        text_color,
    );
    let desired = vec2(
        min_size.x.max(galley.size().x + 20.0_f32),
        min_size.y.max(galley.size().y + 10.0_f32),
    );
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let hovered = response.hovered();
    let hov = theme::hover_progress(ui.ctx(), ("design_moonlight_capsule", response.id), hovered)
        .clamp(0.0_f32, 1.0_f32);
    let painter = ui.painter();
    let radius_u8 = ((rect.height() * 0.5_f32).round() as u8).clamp(10, 16);
    let radius = CornerRadius::same(radius_u8);

    // 底层微光投影与半透明琉璃胶囊底色
    if active {
        let glow_alpha = (28.0_f32 + 26.0_f32 * hov).round() as u8;
        painter.rect_filled(
            rect.expand(1.5_f32),
            CornerRadius::same(radius_u8.saturating_add(2)),
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), glow_alpha),
        );
        let fill_alpha = (66.0_f32 + 34.0_f32 * hov).round() as u8;
        painter.rect_filled(
            rect,
            radius,
            Color32::from_rgba_unmultiplied(
                ((accent.r() as u16 + 44) / 2) as u8,
                ((accent.g() as u16 + 46) / 2) as u8,
                ((accent.b() as u16 + 92) / 2) as u8,
                fill_alpha,
            ),
        );
        theme::paint_top_light(painter, rect, radius_u8, 0.72_f32 + 0.28_f32 * hov);
        let r_top = (radius_u8 as f32)
            .min(rect.width() * 0.5_f32)
            .min(rect.height() * 0.5_f32);
        if rect.width() > r_top * 2.0_f32 + 2.0_f32 {
            painter.line_segment(
                [
                    pos2(rect.left() + r_top, rect.top() + 1.0_f32),
                    pos2(rect.right() - r_top, rect.top() + 1.0_f32),
                ],
                Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (108.0_f32 + 42.0_f32 * hov) as u8),
                ),
            );
        }
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(
                    accent.r().saturating_add(42),
                    accent.g().saturating_add(38),
                    accent.b().saturating_add(28),
                    (158.0_f32 + 54.0_f32 * hov) as u8,
                ),
            ),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, radius, theme::GLASS_LO);
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, theme::EDGE), StrokeKind::Inside);
    }

    // 左侧微型月光星芒点缀 + 右侧居中中文文案
    let star_center = pos2(rect.left() + 12.0_f32, rect.center().y);
    let star_col = if active { accent } else { theme::FAINT };
    theme::sparkle(painter, star_center, 3.6_f32, star_col);

    let text_area_left = rect.left() + 20.0_f32;
    let text_area_w = (rect.right() - text_area_left - 6.0_f32).max(1.0_f32);
    let text_x = text_area_left + ((text_area_w - galley.size().x) * 0.5_f32).max(0.0_f32);
    painter.galley(
        pos2(text_x, rect.center().y - galley.size().y * 0.5_f32),
        galley,
        text_color,
    );

    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

// ─────────────────────────────── 左栏：模板 / 元素 / 图库 ───────────────────────────────

#[allow(clippy::too_many_arguments)]
fn draw_left_sidebar(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    gallery: &[DesignGalleryThumb<'_>],
    stage_rect: Option<Rect>,
    height: f32,
    edited: &mut bool,
    actions: &mut Vec<DesignBoardAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_height((height - 22.0).max(320.0));
            // 3 枚胶囊切换
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let tab_w = ((ui.available_width() - 8.0) / 3.0).max(54.0);
                for tab in DesignLeftTab::ALL {
                    let active = state.left_tab == tab;
                    if theme::pill_button(ui, tab.label(), active, vec2(tab_w, 28.0)).clicked() {
                        state.left_tab = tab;
                    }
                }
            });

            ui.add_space(8.0);
            let scroll_h = (ui.available_height() - 4.0).max(200.0);
            egui::ScrollArea::vertical()
                .id_salt("design_board_left_scroll")
                .max_height(scroll_h)
                .auto_shrink([false, false])
                .show(ui, |ui| match state.left_tab {
                    DesignLeftTab::Templates => {
                        draw_left_templates(ui, state, doc, view, stage_rect, edited);
                    }
                    DesignLeftTab::Elements => {
                        draw_left_elements(ui, state, doc, view, stage_rect, edited);
                    }
                    DesignLeftTab::Gallery => {
                        draw_left_gallery(ui, state, gallery, actions);
                    }
                });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn draw_left_templates(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    stage_rect: Option<Rect>,
    edited: &mut bool,
) {
    ui.label(
        RichText::new("一键海报与分镜模板")
            .size(theme::text::CAPTION)
            .strong()
            .color(theme::DIM),
    );
    ui.label(
        RichText::new("点击立即铺设，支持随时 Ctrl+Z 还原")
            .size(theme::text::MICRO)
            .color(theme::FAINT),
    );
    ui.add_space(6.0);

    for template in DesignTemplate::ALL {
        let card_w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(card_w, 96.0), Sense::click());
        let hovered = resp.hovered();
        let painter = ui.painter();
        let rad = CornerRadius::same(12);
        painter.rect_filled(
            rect,
            rad,
            if hovered { theme::GLASS_HI } else { theme::GLASS_LO },
        );
        painter.rect_stroke(
            rect,
            rad,
            Stroke::new(
                1.0_f32,
                if hovered {
                    theme::LAVENDER
                } else {
                    theme::EDGE
                },
            ),
            StrokeKind::Inside,
        );

        // 左侧微缩版式示意图
        let thumb_rect = Rect::from_min_size(rect.min + vec2(8.0, 10.0), vec2(56.0, 76.0));
        paint_template_miniature(painter, template, thumb_rect);

        // 右侧标题、比例与说明
        let text_left = thumb_rect.right() + 10.0;
        let clip = painter.with_clip_rect(rect.shrink(6.0));
        clip.text(
            pos2(text_left, rect.top() + 12.0),
            egui::Align2::LEFT_TOP,
            template.title_zh(),
            FontId::proportional(theme::text::BODY),
            theme::INK,
        );

        // 比例小徽章
        let badge_rect = Rect::from_min_size(pos2(text_left, rect.top() + 33.0), vec2(42.0, 17.0));
        clip.rect_filled(
            badge_rect,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(142, 166, 255, 58),
        );
        clip.text(
            badge_rect.center(),
            egui::Align2::CENTER_CENTER,
            template.preset().as_str(),
            FontId::proportional(10.0),
            theme::ACCENT,
        );

        // 说明文字自动换行（避免右边缘裁字）
        let sub_wrap_w = (rect.right() - text_left - 8.0).max(60.0);
        let sub_galley = painter.layout(
            template.subtitle_zh().to_owned(),
            FontId::proportional(10.0),
            theme::FAINT,
            sub_wrap_w,
        );
        clip.galley(pos2(text_left, rect.top() + 54.0), sub_galley, theme::FAINT);

        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            let created = doc.apply_template(template);
            state.export_preset = template.preset();
            state.selected_frame_id = created.first().cloned();
            if let Some(sr) = stage_rect {
                view.fit(sr, doc.content_rect());
            }
            *edited = true;
            state.status_note = format!("已应用模板「{}」", template.title_zh());
        }
        ui.add_space(6.0);
    }
}

fn paint_template_miniature(painter: &egui::Painter, template: DesignTemplate, rect: Rect) {
    painter.rect_filled(
        rect,
        CornerRadius::same(7),
        Color32::from_rgba_unmultiplied(16, 18, 42, 235),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(210, 212, 255, 68)),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(5.0);
    match template {
        DesignTemplate::MoonlightPoster => {
            // 上主图 + 下玻璃卡
            let top = Rect::from_min_size(inner.min, vec2(inner.width(), inner.height() * 0.56));
            let bot = Rect::from_min_max(
                pos2(inner.left(), top.bottom() + 4.0),
                inner.max,
            );
            painter.rect_filled(top, CornerRadius::same(4), Color32::from_rgba_unmultiplied(120, 146, 255, 86));
            painter.rect_filled(bot, CornerRadius::same(4), Color32::from_rgba_unmultiplied(185, 164, 245, 74));
            theme::sparkle(painter, top.right_top() + vec2(-6.0, 6.0), 3.5, theme::LAVENDER);
        }
        DesignTemplate::CinemaStoryboard4 => {
            // 2x2 四格分镜
            let cell_w = (inner.width() - 4.0) * 0.5;
            let cell_h = (inner.height() - 10.0) * 0.5;
            for r in 0..2 {
                for c in 0..2 {
                    let cell = Rect::from_min_size(
                        inner.min + vec2(c as f32 * (cell_w + 4.0), 3.0 + r as f32 * (cell_h + 4.0)),
                        vec2(cell_w, cell_h),
                    );
                    painter.rect_filled(cell, CornerRadius::same(3), Color32::from_rgba_unmultiplied(142, 166, 255, 80));
                    painter.rect_stroke(cell, CornerRadius::same(3), Stroke::new(0.8_f32, theme::LAVENDER), StrokeKind::Inside);
                }
            }
        }
        DesignTemplate::GlassPromoCard => {
            // 左右双栏
            let card = Rect::from_center_size(inner.center(), vec2(inner.width(), inner.width()));
            painter.rect_filled(card, CornerRadius::same(5), Color32::from_rgba_unmultiplied(64, 68, 128, 120));
            let left = Rect::from_min_size(card.min + vec2(3.0, 5.0), vec2(card.width() * 0.44, card.height() - 10.0));
            painter.rect_filled(left, CornerRadius::same(3), Color32::from_rgba_unmultiplied(110, 224, 190, 96));
            for line in 0..3 {
                let y = card.top() + 8.0 + line as f32 * 8.0;
                painter.line_segment(
                    [pos2(left.right() + 4.0, y), pos2(card.right() - 4.0, y)],
                    Stroke::new(1.5_f32, theme::DIM),
                );
            }
        }
        DesignTemplate::ShortVideoCover => {
            // 9:16 细高竖屏
            let frame = Rect::from_center_size(inner.center(), vec2(inner.width() * 0.72, inner.height()));
            painter.rect_filled(frame, CornerRadius::same(4), Color32::from_rgba_unmultiplied(142, 166, 255, 76));
            let pill = Rect::from_min_size(frame.min + vec2(4.0, 4.0), vec2(frame.width() * 0.6, 7.0));
            painter.rect_filled(pill, CornerRadius::same(3), theme::LAVENDER);
            let foot = Rect::from_min_max(pos2(frame.left() + 3.0, frame.bottom() - 18.0), frame.max - vec2(3.0, 3.0));
            painter.rect_filled(foot, CornerRadius::same(3), Color32::from_rgba_unmultiplied(244, 242, 255, 86));
        }
    }
}

fn draw_left_elements(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    stage_rect: Option<Rect>,
    edited: &mut bool,
) {
    // 1. 画板规格
    ui.label(RichText::new("画板规格").size(theme::text::CAPTION).strong().color(theme::ACCENT));
    ui.add_space(4.0);
    for preset in FramePreset::ALL {
        let selected = state.export_preset == preset;
        if theme::pill_button(ui, preset.label_zh(), selected, vec2(ui.available_width(), 28.0))
            .clicked()
        {
            state.export_preset = preset;
            let id = spawn_centered_node(doc, view, stage_rect, make_default_frame(preset));
            state.selected_frame_id = Some(id);
            *edited = true;
            state.status_note = format!("已新建画板：{}", preset.label_zh());
        }
        ui.add_space(4.0);
    }

    ui.add_space(8.0);
    ui.label(RichText::new("文字与分镜便签").size(theme::text::CAPTION).strong().color(theme::ACCENT));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let half = ((ui.available_width() - 6.0) * 0.5).max(70.0);
        if theme::pill_button(ui, "+ 主标题", false, vec2(half, 28.0)).clicked() {
            spawn_centered_node(
                doc,
                view,
                stage_rect,
                make_default_text("月光映画面", 40.0, true, true),
            );
            *edited = true;
            state.status_note = "已添加居中主标题".to_owned();
        }
        if theme::pill_button(ui, "+ 正文", false, vec2(half, 28.0)).clicked() {
            spawn_centered_node(
                doc,
                view,
                stage_rect,
                make_default_text("在这里输入副标题或画面说明", 20.0, false, false),
            );
            *edited = true;
            state.status_note = "已添加正文段落".to_owned();
        }
    });
    ui.add_space(4.0);
    if theme::pill_button(ui, "+ 分镜脚本便签", false, vec2(ui.available_width(), 28.0)).clicked() {
        spawn_centered_node(doc, view, stage_rect, make_default_note());
        *edited = true;
        state.status_note = "已添加分镜脚本便签".to_owned();
    }

    ui.add_space(8.0);
    ui.label(RichText::new("几何与琉璃形状").size(theme::text::CAPTION).strong().color(theme::ACCENT));
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        let tile_w = ((ui.available_width() - 6.0) * 0.5).max(86.0);
        for shape in DesignShape::ALL {
            if theme::pill_button(ui, shape.label_zh(), false, vec2(tile_w, 28.0)).clicked() {
                spawn_centered_node(doc, view, stage_rect, make_default_shape(shape));
                *edited = true;
                state.status_note = format!("已添加{}", shape.label_zh());
            }
        }
    });

    ui.add_space(8.0);
    ui.label(RichText::new("月光矢量贴纸").size(theme::text::CAPTION).strong().color(theme::ACCENT));
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        let tile_w = ((ui.available_width() - 6.0) * 0.5).max(86.0);
        for kind in StickerKind::ALL {
            if theme::pill_button(ui, kind.label_zh(), false, vec2(tile_w, 28.0)).clicked() {
                spawn_centered_node(doc, view, stage_rect, make_default_sticker(kind));
                *edited = true;
                state.status_note = format!("已添加贴纸：{}", kind.label_zh());
            }
        }
    });
}

fn draw_left_gallery(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    gallery: &[DesignGalleryThumb<'_>],
    actions: &mut Vec<DesignBoardAction>,
) {
    ui.label(
        RichText::new(format!("图库作品（{}）", gallery.len()))
            .size(theme::text::CAPTION)
            .strong()
            .color(theme::DIM),
    );
    ui.label(
        RichText::new("点击任意作品直接放入画布中央")
            .size(theme::text::MICRO)
            .color(theme::FAINT),
    );
    ui.add_space(6.0);

    if gallery.is_empty() {
        theme::glass_sunken().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.label(
                    RichText::new("暂无可置入的图库作品")
                        .size(theme::text::CAPTION)
                        .color(theme::DIM),
                );
                ui.label(
                    RichText::new("先去生图页创作后，作品会自动出现在这里")
                        .size(theme::text::MICRO)
                        .color(theme::FAINT),
                );
                ui.add_space(16.0);
            });
        });
        return;
    }

    let gap = 6.0_f32;
    let col_w = ((ui.available_width() - gap) * 0.5).max(82.0);
    let tile_h = col_w * 0.92;

    for row in gallery.chunks(2) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for thumb in row {
                let (rect, resp) = ui.allocate_exact_size(vec2(col_w, tile_h), Sense::click());
                let hovered = resp.hovered();
                let painter = ui.painter();
                let rad = CornerRadius::same(10);
                painter.rect_filled(rect, rad, theme::GLASS_LO);

                if let Some(tex) = thumb.texture {
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    theme::paint_rounded_image(painter, tex.id(), rect.shrink(1.0), uv, 9, theme::GLASS_LO);
                } else {
                    painter.text(
                        rect.center() - vec2(0.0, 8.0),
                        egui::Align2::CENTER_CENTER,
                        "载入中",
                        FontId::proportional(theme::text::MICRO),
                        theme::FAINT,
                    );
                }

                // 底部磨砂标签条
                let bar = Rect::from_min_max(
                    pos2(rect.left(), rect.bottom() - 22.0),
                    rect.max,
                );
                painter.rect_filled(
                    bar,
                    CornerRadius { nw: 0, ne: 0, sw: 10, se: 10 },
                    Color32::from_rgba_unmultiplied(12, 14, 32, 208),
                );
                painter.with_clip_rect(bar.shrink(3.0)).text(
                    bar.center(),
                    egui::Align2::CENTER_CENTER,
                    truncate_chars(thumb.label, 9),
                    FontId::proportional(10.0),
                    theme::INK,
                );

                painter.rect_stroke(
                    rect,
                    rad,
                    Stroke::new(
                        if hovered { 1.5_f32 } else { 1.0_f32 },
                        if hovered { theme::ACCENT } else { theme::EDGE },
                    ),
                    StrokeKind::Inside,
                );

                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    actions.push(DesignBoardAction::PlaceGalleryImage {
                        job_id: thumb.job_id.to_owned(),
                        asset_id: thumb.asset_id.to_owned(),
                        label: thumb.label.to_owned(),
                    });
                    state.status_note = format!("已请求置入图库作品：{}", truncate_chars(thumb.label, 16));
                }
            }
        });
        ui.add_space(gap);
    }
}

// ─────────────────────────────── 中栏：无限画布舞台 ───────────────────────────────

#[allow(clippy::too_many_arguments)]
fn draw_center_stage(
    ui: &mut egui::Ui,
    doc: &mut CanvasDoc,
    view: &mut Viewport,
    gallery: &[DesignGalleryThumb<'_>],
    canvas_textures: &HashMap<String, egui::TextureHandle>,
    canvas_digest: &str,
    height: f32,
    show_digest: &mut bool,
    edited: &mut bool,
    actions: &mut Vec<DesignBoardAction>,
) -> Rect {
    let mut out_stage_rect = Rect::NOTHING;

    let inner = theme::glass_raised()
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_height((height - 20.0).max(320.0));
            let footer_h = if *show_digest { 126.0 } else { 30.0 };
            let stage_h = (height - footer_h - 24.0).max(240.0);
            let stage_w = ui.available_width();
            let (stage_rect, _) = ui.allocate_exact_size(vec2(stage_w, stage_h), Sense::hover());
            out_stage_rect = stage_rect;

            // 首次进入且画布已有内容时，自动将全貌居中适应视口（如预加载模板 / Agent 同步设计）
            let auto_fit_id = ui.id().with("design_board_auto_fit_done");
            let auto_fit_done: bool = ui.ctx().data(|d| d.get_temp(auto_fit_id)).unwrap_or(false);
            if !auto_fit_done && !doc.items.is_empty() && stage_rect.width() > 80.0 && stage_rect.height() > 80.0 {
                view.fit(stage_rect, doc.content_rect());
                ui.ctx().data_mut(|d| d.insert_temp(auto_fit_id, true));
            }

            // 纹理查找：先查宿主 canvas_textures，再查当前图库页，未命中且含 job_id:asset_id 则收集异步拉取
            let missing_keys: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
            let seen_missing: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
            let resolve_texture = |key: &str| -> Option<egui::TextureHandle> {
                let target = key.trim();
                if target.is_empty() {
                    return None;
                }
                if let Some(tex) = canvas_textures.get(target) {
                    return Some(tex.clone());
                }
                if let Some((_, asset_part)) = target.split_once(':') {
                    if let Some(tex) = canvas_textures.get(asset_part) {
                        return Some(tex.clone());
                    }
                }
                if let Some(found) = gallery.iter().find_map(|thumb| {
                    let full = if thumb.job_id.is_empty() {
                        thumb.asset_id.to_owned()
                    } else {
                        format!("{}:{}", thumb.job_id, thumb.asset_id)
                    };
                    if thumb.asset_id == target || full == target {
                        thumb.texture.cloned()
                    } else {
                        None
                    }
                }) {
                    return Some(found);
                }
                if let Some((job_id, asset_id)) = target.split_once(':') {
                    if !job_id.trim().is_empty() && !asset_id.trim().is_empty() {
                        let norm = format!("{}:{}", job_id.trim(), asset_id.trim());
                        if seen_missing.borrow_mut().insert(norm) {
                            missing_keys
                                .borrow_mut()
                                .push((job_id.trim().to_owned(), asset_id.trim().to_owned()));
                        }
                    }
                }
                None
            };

            let canvas_resp = canvas::draw_canvas(ui, doc, view, stage_rect, &resolve_texture);
            if canvas_resp.moved.is_some()
                || canvas_resp.resized.is_some()
                || canvas_resp.structure_changed
            {
                *edited = true;
            }
            let pending_tex = missing_keys.into_inner();
            if !pending_tex.is_empty() {
                actions.push(DesignBoardAction::RequestCanvasTextures { keys: pending_tex });
            }

            // 空画布时的轻盈引导提示（不拦截鼠标交互）
            if doc.items.is_empty() {
                let painter = ui.painter();
                theme::sparkle(
                    painter,
                    stage_rect.center() - vec2(0.0, 26.0),
                    11.0,
                    theme::LAVENDER,
                );
                painter.text(
                    stage_rect.center() + vec2(0.0, 4.0),
                    egui::Align2::CENTER_CENTER,
                    "从左栏选择「模板 / 元素 / 图库」，或在顶部一键添加设计图层",
                    FontId::proportional(theme::text::BODY),
                    theme::DIM,
                );
                painter.text(
                    stage_rect.center() + vec2(0.0, 26.0),
                    egui::Align2::CENTER_CENTER,
                    "支持 8 向控点缩放 · 智能磁吸对齐 · 电影分镜直通视频工坊",
                    FontId::proportional(theme::text::CAPTION),
                    theme::FAINT,
                );
            }

            // 舞台边框高光描边
            ui.painter().rect_stroke(
                stage_rect,
                CornerRadius::same(12),
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(214, 210, 255, 42)),
                StrokeKind::Inside,
            );

            ui.add_space(6.0);

            // 底部极细操作提示栏 + Agent 摘要折叠开关
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(
                        "拖拽移动 · 8向控点缩放 · Shift+拖拽框选 · Delete删除 · 滚轮缩放",
                    )
                    .size(10.5)
                    .color(theme::FAINT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle_txt = if *show_digest {
                        "收起 Agent 摘要"
                    } else {
                        "查看 Agent 摘要"
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(toggle_txt)
                                    .size(10.5)
                                    .color(theme::ACCENT),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        *show_digest = !*show_digest;
                    }
                    ui.label(
                        RichText::new(format!(
                            "图层 {} · 选中 {}",
                            doc.items.len(),
                            doc.selected_ids.len()
                        ))
                        .size(10.5)
                        .color(theme::DIM),
                    );
                });
            });

            if *show_digest {
                ui.add_space(4.0);
                theme::glass_sunken()
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("design_board_digest_scroll")
                            .max_height(78.0)
                            .show(ui, |ui| {
                                let text = if canvas_digest.trim().is_empty() {
                                    "尚未同步画布给 Agent，点击顶部「同步给 Agent」即可生成结构摘要。"
                                } else {
                                    canvas_digest
                                };
                                ui.label(
                                    RichText::new(text)
                                        .size(10.5)
                                        .monospace()
                                        .color(theme::DIM),
                                );
                            });
                    });
            }
        });
    theme::refract_after(ui, inner.response.rect);

    out_stage_rect
}

// ─────────────────────────────── 右栏：图层栈与属性检视器 ───────────────────────────────

fn draw_right_inspector(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    gallery: &[DesignGalleryThumb<'_>],
    height: f32,
    edited: &mut bool,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            let inner_h = (height - 24.0).max(300.0);
            ui.set_min_height(inner_h);
            ui.set_max_height(inner_h);
            let top_y = ui.cursor().top();
            let layer_h = (inner_h * 0.38).clamp(132.0, 240.0);

            // ── 上半：图层栈列表（内部按实测头部高度扣除，绝不撑超 layer_h） ──
            draw_layer_stack(ui, state, doc, layer_h, edited);

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            // ── 下半：属性检视器（精确吃满剩余高度，防止底部半截裁切） ──
            let used_h = (ui.cursor().top() - top_y).max(0.0);
            let prop_h = (inner_h - used_h - 4.0).max(110.0);
            egui::ScrollArea::vertical()
                .id_salt("design_board_inspector_scroll")
                .max_height(prop_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    draw_property_inspector(ui, state, doc, gallery, edited);
                });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn draw_layer_stack(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    max_h: f32,
    edited: &mut bool,
) {
    let section_top = ui.cursor().top();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("图层栈（{}）", doc.items.len()))
                .size(theme::text::CAPTION)
                .strong()
                .color(theme::INK),
        );
    });
    ui.add_space(4.0);

    // 快捷图层排序 / 复制 / 删除条
    let primary_id = doc.selected_node().map(|n| n.id);
    let has_sel = primary_id.is_some();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        if ui
            .add_enabled(has_sel, egui::Button::new(RichText::new("置顶").size(10.5)))
            .clicked()
        {
            if let Some(id) = primary_id.as_deref() {
                if doc.bring_to_front(id) {
                    *edited = true;
                }
            }
        }
        if ui
            .add_enabled(has_sel, egui::Button::new(RichText::new("上移").size(10.5)))
            .clicked()
        {
            if let Some(id) = primary_id.as_deref() {
                if doc.move_layer_up(id) {
                    *edited = true;
                }
            }
        }
        if ui
            .add_enabled(has_sel, egui::Button::new(RichText::new("下移").size(10.5)))
            .clicked()
        {
            if let Some(id) = primary_id.as_deref() {
                if doc.move_layer_down(id) {
                    *edited = true;
                }
            }
        }
        if ui
            .add_enabled(has_sel, egui::Button::new(RichText::new("置底").size(10.5)))
            .clicked()
        {
            if let Some(id) = primary_id.as_deref() {
                if doc.send_to_back(id) {
                    *edited = true;
                }
            }
        }
        if ui
            .add_enabled(has_sel, egui::Button::new(RichText::new("复制").size(10.5)))
            .clicked()
        {
            let clones = doc.duplicate_selected();
            if !clones.is_empty() {
                *edited = true;
                state.status_note = format!("已复制 {} 个图层", clones.len());
            }
        }
        if ui
            .add_enabled(
                has_sel,
                egui::Button::new(RichText::new("删除").size(10.5).color(theme::ERR)),
            )
            .clicked()
        {
            let removed = doc.delete_selected();
            if removed > 0 {
                *edited = true;
                state.status_note = format!("已删除 {removed} 个图层");
            }
        }
    });

    ui.add_space(4.0);

    // 按 z 倒序展示（最顶层在最上面）
    let mut nodes = doc.nodes();
    nodes.reverse();

    let header_used = (ui.cursor().top() - section_top).max(48.0);
    let list_h = (max_h - header_used).max(64.0);
    egui::ScrollArea::vertical()
        .id_salt("design_board_layer_list")
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if nodes.is_empty() {
                ui.label(
                    RichText::new("画布暂无图层")
                        .size(theme::text::MICRO)
                        .color(theme::FAINT),
                );
                return;
            }
            let shift_down = ui.input(|i| i.modifiers.shift);
            for node in &nodes {
                let row_w = ui.available_width();
                let (row_rect, row_resp) =
                    ui.allocate_exact_size(vec2(row_w, 26.0), Sense::click());
                let hovered = row_resp.hovered();
                let painter = ui.painter().clone();

                let fill = if node.selected {
                    Color32::from_rgba_unmultiplied(134, 126, 240, 88)
                } else if hovered {
                    theme::GLASS_HI
                } else {
                    Color32::from_rgba_unmultiplied(20, 22, 48, 120)
                };
                painter.rect_filled(row_rect, CornerRadius::same(7), fill);
                if node.selected {
                    painter.rect_stroke(
                        row_rect,
                        CornerRadius::same(7),
                        Stroke::new(1.0_f32, theme::ACCENT),
                        StrokeKind::Inside,
                    );
                }

                // 类型小徽标
                let (tag, tag_col) = element_badge(&node.element);
                let badge = Rect::from_min_size(row_rect.min + vec2(5.0, 4.0), vec2(22.0, 18.0));
                painter.rect_filled(
                    badge,
                    CornerRadius::same(5),
                    Color32::from_rgba_unmultiplied(tag_col.r(), tag_col.g(), tag_col.b(), 54),
                );
                painter.text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    tag,
                    FontId::proportional(10.0),
                    tag_col,
                );

                // 右侧显隐 / 锁定微型矢量按钮区
                let lock_rect = Rect::from_min_size(
                    pos2(row_rect.right() - 24.0, row_rect.top() + 3.0),
                    vec2(20.0, 20.0),
                );
                let vis_rect = Rect::from_min_size(
                    pos2(row_rect.right() - 46.0, row_rect.top() + 3.0),
                    vec2(20.0, 20.0),
                );

                let vis_resp = ui.interact(
                    vis_rect,
                    ui.id().with(("layer_vis", &node.id)),
                    Sense::click(),
                );
                let lock_resp = ui.interact(
                    lock_rect,
                    ui.id().with(("layer_lock", &node.id)),
                    Sense::click(),
                );

                paint_eye_icon(
                    &painter,
                    vis_rect.center(),
                    node.visible,
                    if node.visible { theme::DIM } else { theme::FAINT },
                );
                paint_lock_icon(
                    &painter,
                    lock_rect.center(),
                    node.locked,
                    if node.locked { theme::WARN } else { theme::FAINT },
                );

                // 名称文本（裁切在徽标与图标之间）
                let name_clip = Rect::from_min_max(
                    pos2(badge.right() + 6.0, row_rect.top()),
                    pos2(vis_rect.left() - 4.0, row_rect.bottom()),
                );
                let display = if node.label.trim().is_empty() {
                    node.element.display_label()
                } else {
                    node.label.clone()
                };
                painter.with_clip_rect(name_clip).text(
                    pos2(name_clip.left(), row_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    truncate_chars(&display, 14),
                    FontId::proportional(11.0),
                    if node.visible { theme::INK } else { theme::FAINT },
                );

                if vis_resp.clicked() {
                    if doc.set_visible(&node.id, !node.visible) {
                        *edited = true;
                    }
                } else if lock_resp.clicked() {
                    if doc.set_locked(&node.id, !node.locked) {
                        *edited = true;
                    }
                } else if row_resp.clicked() {
                    if shift_down {
                        doc.toggle_select(&node.id);
                    } else {
                        doc.select_only(Some(&node.id));
                    }
                    *edited = true;
                    if matches!(node.element, DesignElement::Frame { .. }) {
                        state.selected_frame_id = Some(node.id.clone());
                    }
                }
                ui.add_space(3.0);
            }
        });
}

fn draw_property_inspector(
    ui: &mut egui::Ui,
    state: &mut DesignBoardState,
    doc: &mut CanvasDoc,
    gallery: &[DesignGalleryThumb<'_>],
    edited: &mut bool,
) {
    // 导出目标画板选择（若存在多个画板）
    let frames = doc.frames();
    if !frames.is_empty() {
        ui.horizontal(|ui| {
            ui.label(RichText::new("导出画板").size(10.5).color(theme::FAINT));
            let current_label = state
                .selected_frame_id
                .as_deref()
                .and_then(|fid| frames.iter().find(|f| f.id == fid))
                .map(|f| truncate_chars(&f.label, 12))
                .unwrap_or_else(|| "自动（选区/全画布）".to_owned());
            egui::ComboBox::from_id_salt("design_board_export_frame")
                .selected_text(RichText::new(current_label).size(10.5))
                .width(156.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(state.selected_frame_id.is_none(), "自动（选区/全画布）")
                        .clicked()
                    {
                        state.selected_frame_id = None;
                    }
                    for f in &frames {
                        let chosen = state.selected_frame_id.as_deref() == Some(f.id.as_str());
                        if ui
                            .selectable_label(chosen, truncate_chars(&f.label, 18))
                            .clicked()
                        {
                            state.selected_frame_id = Some(f.id.clone());
                        }
                    }
                });
        });
        ui.add_space(6.0);
    }

    let Some(original) = doc.selected_node() else {
        ui.label(
            RichText::new("属性检视器")
                .size(theme::text::CAPTION)
                .strong()
                .color(theme::INK),
        );
        ui.add_space(6.0);
        theme::glass_sunken().show(ui, |ui| {
            ui.label(
                RichText::new("点击画布元素或图层栈中的节点，即可在此精修坐标、样式、配色与文案。")
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
            ui.add_space(6.0);
            let sb_count = doc.storyboard_image_sequence().len();
            ui.label(
                RichText::new(format!(
                    "总图层：{} · 画板：{} · 可送视频分镜：{}",
                    doc.items.len(),
                    frames.len(),
                    sb_count
                ))
                .size(theme::text::MICRO)
                .color(theme::DIM),
            );
        });
        return;
    };

    let mut edit = original.clone();
    let (badge_tag, badge_col) = element_badge(&edit.element);

    // 连续交互 Undo 合并：滑块/DragValue 拖拽与 TextEdit 聚焦输入期间仅在首帧压入 1 次 Undo
    let undo_mem_id = ui.id().with("design_inspector_continuous_undo");
    let mut continuous_started = false;
    let mut continuous_active = false;
    let mut track_continuous = |resp: &egui::Response| {
        if resp.drag_started() || resp.gained_focus() {
            continuous_started = true;
        }
        if resp.dragged() || resp.has_focus() || resp.drag_stopped() || resp.lost_focus() {
            continuous_active = true;
        }
    };

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("属性检视器")
                .size(theme::text::CAPTION)
                .strong()
                .color(theme::INK),
        );
        ui.label(
            RichText::new(format!("· {badge_tag}"))
                .size(theme::text::MICRO)
                .color(badge_col),
        );
        if edit.locked {
            ui.label(RichText::new("已锁定").size(10.0).color(theme::WARN));
        }
    });
    ui.add_space(6.0);

    // 1. 通用属性：图层名称
    ui.label(RichText::new("图层名称").size(10.5).color(theme::FAINT));
    theme::glass_sunken()
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut edit.label)
                    .hint_text("输入图层名称")
                    .background_color(Color32::TRANSPARENT)
                    .text_color(theme::INK)
                    .frame(false)
                    .desired_width(f32::INFINITY),
            );
            track_continuous(&r);
        });
    ui.add_space(6.0);

    // 2. 几何位置与尺寸（X / Y / W / H）
    egui::Grid::new("design_board_geom_grid")
        .num_columns(4)
        .spacing(vec2(6.0, 5.0))
        .show(ui, |ui| {
            ui.label(RichText::new("X").size(10.5).color(theme::FAINT));
            let rx = ui.add(egui::DragValue::new(&mut edit.pos.x).speed(1.0).max_decimals(0));
            track_continuous(&rx);
            ui.label(RichText::new("Y").size(10.5).color(theme::FAINT));
            let ry = ui.add(egui::DragValue::new(&mut edit.pos.y).speed(1.0).max_decimals(0));
            track_continuous(&ry);
            ui.end_row();

            ui.label(RichText::new("宽").size(10.5).color(theme::FAINT));
            let rw = ui.add(
                egui::DragValue::new(&mut edit.size.x)
                    .speed(1.0)
                    .range(24.0..=8192.0)
                    .max_decimals(0),
            );
            track_continuous(&rw);
            ui.label(RichText::new("高").size(10.5).color(theme::FAINT));
            let rh = ui.add(
                egui::DragValue::new(&mut edit.size.y)
                    .speed(1.0)
                    .range(24.0..=8192.0)
                    .max_decimals(0),
            );
            track_continuous(&rh);
            ui.end_row();
        });
    ui.add_space(6.0);

    // 3. 透明度与圆角
    let mut opacity_pct = (edit.opacity * 100.0).round();
    ui.horizontal(|ui| {
        ui.label(RichText::new("透明度").size(10.5).color(theme::FAINT));
        let r = ui.add(egui::Slider::new(&mut opacity_pct, 0.0..=100.0).suffix("%"));
        track_continuous(&r);
        if r.changed() {
            edit.opacity = (opacity_pct / 100.0).clamp(0.0, 1.0);
        }
    });
    ui.horizontal(|ui| {
        ui.label(RichText::new("圆角").size(10.5).color(theme::FAINT));
        let r = ui.add(egui::Slider::new(&mut edit.corner_radius, 0.0..=64.0).suffix("px"));
        track_continuous(&r);
        if r.changed() {
            if let DesignElement::Shape { corner_radius, .. } = &mut edit.element {
                *corner_radius = edit.corner_radius;
            }
        }
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    // 4. 元素专属编辑区
    let mut replaced_label: Option<String> = None;
    match &mut edit.element {
        DesignElement::Text {
            content,
            font_size,
            color,
            align_center,
            bold,
        } => {
            ui.label(RichText::new("文字内容").size(10.5).color(theme::ACCENT));
            theme::glass_sunken()
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    let r = ui.add(
                        egui::TextEdit::multiline(content)
                            .desired_rows(3)
                            .hint_text("输入标题或正文文案")
                            .background_color(Color32::TRANSPARENT)
                            .text_color(theme::INK)
                            .frame(false)
                            .desired_width(f32::INFINITY),
                    );
                    track_continuous(&r);
                });
            edit.label = content.clone();
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("字号").size(10.5).color(theme::FAINT));
                let r = ui.add(egui::Slider::new(font_size, 10.0..=120.0).suffix("px"));
                track_continuous(&r);
            });
            ui.horizontal(|ui| {
                if theme::pill_button(ui, "加粗", *bold, vec2(68.0, 24.0)).clicked() {
                    *bold = !*bold;
                }
                if theme::pill_button(ui, "居中对齐", *align_center, vec2(80.0, 24.0)).clicked() {
                    *align_center = !*align_center;
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("文字配色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "text_col", &TEXT_COLOR_SWATCHES, color);
        }
        DesignElement::Shape {
            shape,
            fill,
            stroke,
            stroke_width,
            corner_radius,
        } => {
            ui.label(RichText::new("形状样式").size(10.5).color(theme::ACCENT));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for candidate in DesignShape::ALL {
                    if theme::pill_button(
                        ui,
                        candidate.label_zh(),
                        *shape == candidate,
                        vec2(64.0, 24.0),
                    )
                    .clicked()
                    {
                        *shape = candidate;
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("描边粗细").size(10.5).color(theme::FAINT));
                let r = ui.add(egui::Slider::new(stroke_width, 0.0..=12.0).suffix("px"));
                track_continuous(&r);
            });
            *corner_radius = edit.corner_radius;
            ui.add_space(4.0);
            ui.label(RichText::new("填充色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "shape_fill", &SHAPE_FILL_SWATCHES, fill);
            ui.add_space(4.0);
            ui.label(RichText::new("描边色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "shape_stroke", &SHAPE_STROKE_SWATCHES, stroke);
        }
        DesignElement::Frame { label, preset, bg } => {
            ui.label(RichText::new("画板设置").size(10.5).color(theme::ACCENT));
            theme::glass_sunken()
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(label)
                            .hint_text("画板 / 镜号标题")
                            .background_color(Color32::TRANSPARENT)
                            .text_color(theme::INK)
                            .frame(false)
                            .desired_width(f32::INFINITY),
                    );
                    track_continuous(&r);
                });
            edit.label = label.clone();
            ui.add_space(6.0);
            ui.label(RichText::new("画幅规格").size(10.5).color(theme::FAINT));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for p in FramePreset::ALL {
                    if theme::pill_button(ui, p.as_str(), *preset == p, vec2(48.0, 24.0)).clicked()
                    {
                        *preset = p;
                        edit.size = p.size();
                        state.export_preset = p;
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("画板底色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "frame_bg", &FRAME_BG_SWATCHES, bg);
        }
        DesignElement::Sticker { kind, tint } => {
            ui.label(RichText::new("贴纸样式").size(10.5).color(theme::ACCENT));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for k in StickerKind::ALL {
                    if theme::pill_button(ui, k.label_zh(), *kind == k, vec2(74.0, 24.0)).clicked()
                    {
                        *kind = k;
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("贴纸光色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "sticker_tint", &TEXT_COLOR_SWATCHES, tint);
        }
        DesignElement::Note { text, color } => {
            ui.label(RichText::new("分镜脚本内容").size(10.5).color(theme::ACCENT));
            theme::glass_sunken()
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    let r = ui.add(
                        egui::TextEdit::multiline(text)
                            .desired_rows(4)
                            .hint_text("填写镜号描述、运镜方式、时长与台词备注")
                            .background_color(Color32::TRANSPARENT)
                            .text_color(theme::INK)
                            .frame(false)
                            .desired_width(f32::INFINITY),
                    );
                    track_continuous(&r);
                });
            edit.label = text.clone();
            ui.add_space(6.0);
            ui.label(RichText::new("便签底色").size(10.5).color(theme::FAINT));
            draw_swatch_row(ui, "note_col", &NOTE_COLOR_SWATCHES, color);
        }
        DesignElement::Image { job_id, asset_id } => {
            ui.label(RichText::new("图片图层").size(10.5).color(theme::ACCENT));
            let bound = if asset_id.is_empty() {
                "尚未绑定图库作品（可点下方按钮快速填入）".to_owned()
            } else {
                format!("作品编号：{}", truncate_chars(asset_id, 20))
            };
            ui.label(RichText::new(bound).size(10.5).color(theme::DIM));
            if !job_id.is_empty() {
                ui.label(
                    RichText::new(format!("任务编号：{}", truncate_chars(job_id, 20)))
                        .size(10.0)
                        .color(theme::FAINT),
                );
            }
            ui.add_space(6.0);
            if !gallery.is_empty() {
                ui.label(RichText::new("快速替换为图库作品").size(10.5).color(theme::FAINT));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                    for thumb in gallery.iter().take(6) {
                        let active = *asset_id == thumb.asset_id;
                        if theme::pill_button(
                            ui,
                            &truncate_chars(thumb.label, 8),
                            active,
                            vec2(64.0, 24.0),
                        )
                        .clicked()
                        {
                            *job_id = thumb.job_id.to_owned();
                            *asset_id = thumb.asset_id.to_owned();
                            edit.label = thumb.label.to_owned();
                            replaced_label = Some(thumb.label.to_owned());
                        }
                    }
                });
            }
        }
    }

    let mut session_recorded: Option<String> = ui.ctx().data(|d| d.get_temp(undo_mem_id));
    if continuous_started || session_recorded.as_deref() != Some(original.id.as_str()) {
        session_recorded = None;
    }

    if edit != original {
        *edited = true;
        if continuous_active || continuous_started {
            if session_recorded.as_deref() != Some(original.id.as_str()) {
                doc.push_undo();
                session_recorded = Some(original.id.clone());
            }
            doc.update_node_without_undo(&original.id, |target| {
                *target = edit;
            });
        } else {
            doc.update_node(&original.id, |target| {
                *target = edit;
            });
        }
    }

    if !continuous_active && !continuous_started {
        session_recorded = None;
    }
    ui.ctx()
        .data_mut(|d| d.insert_temp(undo_mem_id, session_recorded));

    if let Some(lbl) = replaced_label {
        state.status_note = format!("已替换图片图层为：{}", truncate_chars(&lbl, 16));
    }
}

fn draw_swatch_row(
    ui: &mut egui::Ui,
    id_salt: &str,
    swatches: &[(&str, [u8; 4])],
    current: &mut [u8; 4],
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (idx, (name, rgba)) in swatches.iter().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
            let selected = *current == *rgba;
            let painter = ui.painter();
            let rad = CornerRadius::same(6);
            if rgba[3] == 0 {
                // 透明斜线标示
                painter.rect_filled(rect, rad, Color32::from_rgb(24, 26, 46));
                painter.line_segment(
                    [rect.left_bottom() + vec2(4.0_f32, -4.0_f32), rect.right_top() + vec2(-4.0_f32, 4.0_f32)],
                    Stroke::new(1.4_f32, theme::ERR),
                );
            } else {
                painter.rect_filled(
                    rect,
                    rad,
                    Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3].max(160)),
                );
            }
            painter.rect_stroke(
                rect,
                rad,
                Stroke::new(
                    if selected { 2.0_f32 } else { 1.0_f32 },
                    if selected {
                        Color32::WHITE
                    } else if resp.hovered() {
                        theme::LAVENDER
                    } else {
                        theme::EDGE
                    },
                ),
                StrokeKind::Inside,
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp
                .on_hover_text(format!("{name} #{idx}"))
                .clicked()
            {
                *current = *rgba;
            }
        }
    });
    let _ = id_salt;
}

// ─────────────────────────────── 矢量小图标与文本工具 ───────────────────────────────

fn element_badge(element: &DesignElement) -> (&'static str, Color32) {
    match element {
        DesignElement::Frame { .. } => ("板", theme::ACCENT),
        DesignElement::Image { .. } => ("图", theme::LAVENDER),
        DesignElement::Text { .. } => ("文", theme::INK),
        DesignElement::Shape { .. } => ("形", theme::OK),
        DesignElement::Sticker { .. } => ("贴", theme::WARN),
        DesignElement::Note { .. } => ("签", Color32::from_rgb(244, 174, 210)),
    }
}

fn paint_eye_icon(painter: &egui::Painter, c: Pos2, visible: bool, color: Color32) {
    let stroke = Stroke::new(1.2_f32, color);
    painter.line_segment([c + vec2(-6.0_f32, 0.0_f32), c + vec2(-2.0_f32, -3.5_f32)], stroke);
    painter.line_segment([c + vec2(-2.0_f32, -3.5_f32), c + vec2(2.0_f32, -3.5_f32)], stroke);
    painter.line_segment([c + vec2(2.0_f32, -3.5_f32), c + vec2(6.0_f32, 0.0_f32)], stroke);
    painter.line_segment([c + vec2(-6.0_f32, 0.0_f32), c + vec2(-2.0_f32, 3.5_f32)], stroke);
    painter.line_segment([c + vec2(-2.0_f32, 3.5_f32), c + vec2(2.0_f32, 3.5_f32)], stroke);
    painter.line_segment([c + vec2(2.0_f32, 3.5_f32), c + vec2(6.0_f32, 0.0_f32)], stroke);
    if visible {
        painter.circle_filled(c, 1.8_f32, color);
    } else {
        painter.line_segment([c + vec2(-5.5_f32, 4.5_f32), c + vec2(5.5_f32, -4.5_f32)], stroke);
    }
}

fn paint_lock_icon(painter: &egui::Painter, c: Pos2, locked: bool, color: Color32) {
    let body = Rect::from_center_size(c + vec2(0.0_f32, 2.0_f32), vec2(8.5_f32, 6.0_f32));
    if locked {
        painter.rect_filled(body, CornerRadius::same(1), color);
        painter.circle_stroke(c + vec2(0.0_f32, -2.0_f32), 2.8_f32, Stroke::new(1.3_f32, color));
    } else {
        painter.rect_stroke(body, CornerRadius::same(1), Stroke::new(1.1_f32, color), StrokeKind::Inside);
        painter.line_segment(
            [c + vec2(-2.5_f32, -1.0_f32), c + vec2(-2.5_f32, -4.2_f32)],
            Stroke::new(1.1_f32, color),
        );
        painter.line_segment(
            [c + vec2(-2.5_f32, -4.2_f32), c + vec2(1.5_f32, -4.2_f32)],
            Stroke::new(1.1_f32, color),
        );
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let single = text.replace('\n', " ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

// ─────────────────────── 纯 Rust 零新增依赖软件光栅化导出器 ───────────────────────

/// 将当前设计画板全貌软件光栅化为标准 PNG 字节流（纯 Rust 零新增依赖）。
///
/// - `out_width` / `out_height` 自动安全钳位到 `[256..=2048]` 范围内；
/// - 背景使用月夜星光渐变底色，若画板存在 `Frame` 则按 `z` 序叠加画板自身底色；
/// - 若图片节点对应的 `gallery_id` / `job_id:asset_id` / `asset_id` 命中 `image_sources`，
///   则使用等比 cover 裁切 + 双线性插值采样 + 圆角裁切绘制，否则绘制月光玻璃占位卡。
pub fn render_board_to_png(
    doc: &CanvasDoc,
    out_width: u32,
    out_height: u32,
    image_sources: &HashMap<String, image::RgbaImage>,
) -> Result<Vec<u8>, String> {
    render_board_frame_to_png(doc, None, out_width, out_height, image_sources)
}

/// 将指定画板（`frame_id = Some(id)`）或全画布可见内容（`frame_id = None`）软件光栅化为标准 PNG 字节流。
pub fn render_board_frame_to_png(
    doc: &CanvasDoc,
    frame_id: Option<&str>,
    out_width: u32,
    out_height: u32,
    image_sources: &HashMap<String, image::RgbaImage>,
) -> Result<Vec<u8>, String> {
    let canvas = render_board_to_rgba_image(doc, frame_id, out_width, out_height, image_sources)?;
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|err| format!("编码设计画板 PNG 失败：{err}"))?;
    Ok(bytes.into_inner())
}

/// 纯矢量 / 无外部原图便捷版本：不传入任何图库贴图，快速将画板渲染为标准 PNG 字节流。
pub fn render_board_to_png_vector(
    doc: &CanvasDoc,
    out_width: u32,
    out_height: u32,
) -> Result<Vec<u8>, String> {
    let empty = HashMap::new();
    render_board_to_png(doc, out_width, out_height, &empty)
}

/// 扫描画板中所有可见图片节点，从磁盘图库根目录自动加载关联原图（供 `app.rs` 便捷调用）。
///
/// 依次尝试以下路径布局：`{root}/assets/{job_id}/{asset_id}.{ext}`、
/// `{root}/assets/{asset_id}.{ext}`、`{root}/{job_id}/{asset_id}.{ext}`、`{root}/{asset_id}.{ext}`。
pub fn load_board_image_sources_from_dir(
    doc: &CanvasDoc,
    gallery_root: &Path,
) -> HashMap<String, image::RgbaImage> {
    let mut sources: HashMap<String, image::RgbaImage> = HashMap::new();
    for item in &doc.items {
        if !doc.is_visible(&item.id) {
            continue;
        }
        let meta = doc.meta_for(item);
        let DesignElement::Image { job_id, asset_id } = meta.element else {
            continue;
        };
        let (resolved_job, resolved_asset) = if !asset_id.trim().is_empty() {
            (job_id.trim().to_owned(), asset_id.trim().to_owned())
        } else if let Some(gid) = item.gallery_id.as_deref() {
            split_gallery_ref_local(gid)
        } else {
            continue;
        };
        if resolved_asset.is_empty() {
            continue;
        }
        let primary_key = if resolved_job.is_empty() {
            resolved_asset.clone()
        } else {
            format!("{resolved_job}:{resolved_asset}")
        };
        if sources.contains_key(&primary_key) || sources.contains_key(&resolved_asset) {
            continue;
        }
        if let Some(rgba) = try_open_gallery_asset(gallery_root, &resolved_job, &resolved_asset) {
            if let Some(gid) = item
                .gallery_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if gid != primary_key {
                    sources.insert(gid.to_owned(), rgba.clone());
                }
            }
            sources.insert(primary_key, rgba);
        }
    }
    sources
}

/// 磁盘图库便捷版本：自动从可选 `gallery_root` 目录加载本地原图，并合并可选 `extra_sources` 内存原图后输出标准 PNG。
pub fn render_board_to_png_from_gallery_dir(
    doc: &CanvasDoc,
    out_width: u32,
    out_height: u32,
    gallery_root: Option<&Path>,
    extra_sources: Option<&HashMap<String, image::RgbaImage>>,
) -> Result<Vec<u8>, String> {
    let mut merged = gallery_root
        .map(|root| load_board_image_sources_from_dir(doc, root))
        .unwrap_or_default();
    if let Some(extra) = extra_sources {
        for (key, img) in extra {
            merged.insert(key.clone(), img.clone());
        }
    }
    render_board_to_png(doc, out_width, out_height, &merged)
}

fn split_gallery_ref_local(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    if let Some((job, asset)) = trimmed.split_once(':') {
        (job.trim().to_owned(), asset.trim().to_owned())
    } else {
        (String::new(), trimmed.to_owned())
    }
}

fn try_open_gallery_asset(
    root: &Path,
    job_id: &str,
    asset_id: &str,
) -> Option<image::RgbaImage> {
    const EXTS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(16);
    if !job_id.is_empty() {
        for ext in EXTS {
            candidates.push(root.join("assets").join(job_id).join(format!("{asset_id}.{ext}")));
        }
        for ext in EXTS {
            candidates.push(root.join(job_id).join(format!("{asset_id}.{ext}")));
        }
    }
    for ext in EXTS {
        candidates.push(root.join("assets").join(format!("{asset_id}.{ext}")));
    }
    for ext in EXTS {
        candidates.push(root.join(format!("{asset_id}.{ext}")));
    }
    for path in candidates {
        if path.is_file() {
            if let Ok(img) = image::open(&path) {
                return Some(img.to_rgba8());
            }
        }
    }
    None
}

fn render_board_to_rgba_image(
    doc: &CanvasDoc,
    frame_id: Option<&str>,
    out_width: u32,
    out_height: u32,
    image_sources: &HashMap<String, image::RgbaImage>,
) -> Result<image::RgbaImage, String> {
    let (out_w, out_h) = clamp_board_render_size(out_width, out_height);
    let mut canvas = image::RgbaImage::new(out_w, out_h);

    // 1. 铺设月夜星光渐变底色（深靛夜空 + 长春花蓝/薰衣草双月晕 + 静态微星尘）
    board_raster_moonlight_backdrop(&mut canvas);

    // 2. 确定世界坐标投影区域（若指定画板则精确取该画板，否则取全部可见节点联合包围盒）
    let world_bounds = match frame_id {
        Some(fid) => {
            let Some(item) = doc.items.iter().find(|i| i.id == fid) else {
                return Err(format!("未找到指定画板：{fid}"));
            };
            item.rect()
        }
        None => match doc.content_rect() {
            Some(bounds) => bounds,
            None => return Ok(canvas),
        },
    };

    let bw = world_bounds.width().max(1.0_f32);
    let bh = world_bounds.height().max(1.0_f32);
    let scale = (out_w as f32 / bw).min(out_h as f32 / bh);
    let offset_x = (out_w as f32 - bw * scale) * 0.5_f32;
    let offset_y = (out_h as f32 - bh * scale) * 0.5_f32;

    // 3. 按 z 升序遍历所有可见节点并软件光栅化合成
    let mut order: Vec<usize> = (0..doc.items.len()).collect();
    order.sort_by_key(|&idx| doc.items[idx].z);

    let out_w_f = out_w as f32;
    let out_h_f = out_h as f32;

    for idx in order {
        let item = &doc.items[idx];
        let meta = doc.meta_for(item);
        if !meta.visible {
            continue;
        }
        let opacity = meta.opacity.clamp(0.0_f32, 1.0_f32);
        if opacity <= 0.001_f32 {
            continue;
        }
        let item_rect = item.rect();
        if !item_rect.intersects(world_bounds) {
            continue;
        }

        let x0 = offset_x + (item_rect.left() - world_bounds.left()) * scale;
        let y0 = offset_y + (item_rect.top() - world_bounds.top()) * scale;
        let rw = (item_rect.width() * scale).max(1.0_f32);
        let rh = (item_rect.height() * scale).max(1.0_f32);
        if x0 + rw < -4.0_f32 || y0 + rh < -4.0_f32 || x0 > out_w_f + 4.0_f32 || y0 > out_h_f + 4.0_f32 {
            continue;
        }

        match &meta.element {
            DesignElement::Frame { bg, .. } => {
                let fill_c = board_mul_alpha(*bg, opacity);
                let covers_full = x0 <= 0.5_f32
                    && y0 <= 0.5_f32
                    && (x0 + rw) >= out_w_f - 0.5_f32
                    && (y0 + rh) >= out_h_f - 0.5_f32;
                if covers_full {
                    board_raster_filled_rect(&mut canvas, 0.0_f32, 0.0_f32, out_w_f, out_h_f, fill_c);
                } else {
                    let rad = (meta.corner_radius * scale).max(0.0_f32);
                    board_raster_rounded_rect(
                        &mut canvas,
                        x0,
                        y0,
                        rw,
                        rh,
                        rad,
                        fill_c,
                        board_mul_alpha([214, 218, 255, 76], opacity),
                        (1.2_f32 * scale).clamp(1.0_f32, 3.0_f32),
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
                let fill_c = board_mul_alpha(*fill, opacity);
                let stroke_c = board_mul_alpha(*stroke, opacity);
                let sw = (*stroke_width * scale).max(0.0_f32);
                match shape {
                    DesignShape::Rect => {
                        let rad = (*corner_radius * scale).max(0.0_f32);
                        board_raster_rounded_rect(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            rad,
                            fill_c,
                            stroke_c,
                            sw,
                        );
                    }
                    DesignShape::Pill => {
                        let rad = rw.min(rh) * 0.5_f32;
                        board_raster_rounded_rect(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            rad,
                            fill_c,
                            stroke_c,
                            sw,
                        );
                    }
                    DesignShape::GlassCard => {
                        let rad = (*corner_radius * scale).max(4.0_f32);
                        board_raster_glass_card(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            rad,
                            fill_c,
                            stroke_c,
                            sw.max(1.0_f32),
                            opacity,
                            scale,
                        );
                    }
                    DesignShape::Circle => {
                        board_raster_ellipse(&mut canvas, x0, y0, rw, rh, fill_c, stroke_c, sw);
                    }
                    DesignShape::Divider => {
                        let line_h = sw.max(2.0_f32 * scale).clamp(1.2_f32, rh.max(2.0_f32));
                        let cy = y0 + rh * 0.5_f32;
                        board_raster_divider_faded(&mut canvas, x0, cy, rw, line_h, fill_c);
                    }
                }
            }
            DesignElement::Image { job_id, asset_id } => {
                let rad = (meta.corner_radius * scale).max(0.0_f32);
                let resolved_img = board_lookup_image_source(
                    image_sources,
                    &item.id,
                    item.gallery_id.as_deref(),
                    job_id,
                    asset_id,
                );
                if let Some(src_img) = resolved_img {
                    board_raster_image_cover_bilinear_rounded(
                        &mut canvas,
                        src_img,
                        x0,
                        y0,
                        rw,
                        rh,
                        rad,
                        opacity,
                    );
                    if rad > 0.5_f32 {
                        board_raster_rounded_rect(
                            &mut canvas,
                            x0,
                            y0,
                            rw,
                            rh,
                            rad,
                            [0, 0, 0, 0],
                            board_mul_alpha([236, 232, 255, 48], opacity),
                            1.0_f32,
                        );
                    }
                } else {
                    board_raster_image_glass_placeholder(
                        &mut canvas,
                        x0,
                        y0,
                        rw,
                        rh,
                        rad,
                        opacity,
                        scale,
                        &item.label,
                    );
                }
            }
            DesignElement::Text {
                content,
                font_size,
                color,
                align_center,
                bold,
            } => {
                let text = if content.trim().is_empty() {
                    item.label.as_str()
                } else {
                    content.as_str()
                };
                let px_font = (*font_size * scale).clamp(8.0_f32, 160.0_f32);
                let shadow_col = board_mul_alpha([8, 10, 26, 130], opacity);
                let shift = (1.2_f32 * scale).clamp(1.0_f32, 3.0_f32);
                board_raster_text_block(
                    &mut canvas,
                    text,
                    x0 + shift,
                    y0 + shift,
                    rw,
                    rh,
                    px_font,
                    shadow_col,
                    *align_center,
                    *bold,
                );
                board_raster_text_block(
                    &mut canvas,
                    text,
                    x0,
                    y0,
                    rw,
                    rh,
                    px_font,
                    board_mul_alpha(*color, opacity),
                    *align_center,
                    *bold,
                );
            }
            DesignElement::Note { text, color } => {
                let body = if text.trim().is_empty() {
                    item.label.as_str()
                } else {
                    text.as_str()
                };
                let rad = (meta.corner_radius * scale).max(6.0_f32);
                board_raster_note_card(
                    &mut canvas,
                    x0,
                    y0,
                    rw,
                    rh,
                    rad,
                    *color,
                    opacity,
                    scale,
                    body,
                );
            }
            DesignElement::Sticker { kind, tint } => {
                board_raster_sticker(
                    &mut canvas,
                    *kind,
                    x0,
                    y0,
                    rw,
                    rh,
                    board_mul_alpha(*tint, opacity),
                );
            }
        }
    }

    Ok(canvas)
}

fn board_lookup_image_source<'a>(
    image_sources: &'a HashMap<String, image::RgbaImage>,
    node_id: &str,
    gallery_id: Option<&str>,
    job_id: &str,
    asset_id: &str,
) -> Option<&'a image::RgbaImage> {
    if let Some(gid) = gallery_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(img) = image_sources.get(gid) {
            return Some(img);
        }
        if let Some((_, asset_part)) = gid.split_once(':') {
            if let Some(img) = image_sources.get(asset_part.trim()) {
                return Some(img);
            }
        }
    }
    let j = job_id.trim();
    let a = asset_id.trim();
    if !j.is_empty() && !a.is_empty() {
        let composite = format!("{j}:{a}");
        if let Some(img) = image_sources.get(&composite) {
            return Some(img);
        }
    }
    if !a.is_empty() {
        if let Some(img) = image_sources.get(a) {
            return Some(img);
        }
    }
    image_sources.get(node_id)
}

#[inline]
fn board_mul_alpha(color: [u8; 4], factor: f32) -> [u8; 4] {
    let a = ((color[3] as f32) * factor.clamp(0.0_f32, 1.0_f32))
        .round()
        .clamp(0.0_f32, 255.0_f32) as u8;
    [color[0], color[1], color[2], a]
}

#[inline]
fn board_blend_pixel(dst: &mut image::Rgba<u8>, src: [u8; 4], coverage: f32) {
    let sa = (src[3] as f32 / 255.0_f32) * coverage.clamp(0.0_f32, 1.0_f32);
    if sa <= 0.0005_f32 {
        return;
    }
    let da = dst[3] as f32 / 255.0_f32;
    let out_a = sa + da * (1.0_f32 - sa);
    if out_a <= 0.0005_f32 {
        return;
    }
    let inv_sa = 1.0_f32 - sa;
    for ch in 0..3 {
        let sc = src[ch] as f32;
        let dc = dst[ch] as f32;
        let out_c = (sc * sa + dc * da * inv_sa) / out_a;
        dst[ch] = out_c.round().clamp(0.0_f32, 255.0_f32) as u8;
    }
    dst[3] = (out_a * 255.0_f32).round().clamp(0.0_f32, 255.0_f32) as u8;
}

#[inline]
fn board_pixel_bounds(
    canvas: &image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    pad: f32,
) -> (u32, u32, u32, u32) {
    let cw = canvas.width() as f32;
    let ch = canvas.height() as f32;
    let min_x = (x0 - pad).floor().clamp(0.0_f32, cw) as u32;
    let min_y = (y0 - pad).floor().clamp(0.0_f32, ch) as u32;
    let max_x = (x0 + w + pad).ceil().clamp(0.0_f32, cw) as u32;
    let max_y = (y0 + h + pad).ceil().clamp(0.0_f32, ch) as u32;
    (min_x, min_y, max_x, max_y)
}

#[inline]
fn board_sdf_rounded_box(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    radius: f32,
) -> f32 {
    let r = radius.min(half_w).min(half_h).max(0.0_f32);
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let ox = qx.max(0.0_f32);
    let oy = qy.max(0.0_f32);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0_f32) - r
}

#[inline]
fn board_dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let len_sq = abx * abx + aby * aby;
    let t = if len_sq <= 1e-6_f32 {
        0.0_f32
    } else {
        ((apx * abx + apy * aby) / len_sq).clamp(0.0_f32, 1.0_f32)
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

/// 渲染月夜星光渐变底色（深靛夜空纵向渐变 + 双柔光月晕 + 确定性星尘微光）。
fn board_raster_moonlight_backdrop(canvas: &mut image::RgbaImage) {
    let w = canvas.width();
    let h = canvas.height();
    let wf = (w as f32).max(1.0_f32);
    let hf = (h as f32).max(1.0_f32);
    let min_dim = wf.min(hf);

    let g1_x = wf * 0.18_f32;
    let g1_y = hf * 0.14_f32;
    let g1_r = (min_dim * 0.68_f32).max(1.0_f32);

    let g2_x = wf * 0.84_f32;
    let g2_y = hf * 0.80_f32;
    let g2_r = (min_dim * 0.60_f32).max(1.0_f32);

    for y in 0..h {
        let py = y as f32 + 0.5_f32;
        let ty = py / hf;
        // 顶深靛 (14, 17, 44) → 底星幕紫靛 (30, 26, 70)
        let base_r = 14.0_f32 + 16.0_f32 * ty;
        let base_g = 17.0_f32 + 9.0_f32 * ty;
        let base_b = 44.0_f32 + 26.0_f32 * ty;
        let dy1 = (py - g1_y) / g1_r;
        let dy2 = (py - g2_y) / g2_r;
        for x in 0..w {
            let px = x as f32 + 0.5_f32;
            let dx1 = (px - g1_x) / g1_r;
            let f1 = (1.0_f32 - (dx1 * dx1 + dy1 * dy1).sqrt()).clamp(0.0_f32, 1.0_f32);
            let w1 = f1 * f1 * 0.24_f32;

            let dx2 = (px - g2_x) / g2_r;
            let f2 = (1.0_f32 - (dx2 * dx2 + dy2 * dy2).sqrt()).clamp(0.0_f32, 1.0_f32);
            let w2 = f2 * f2 * 0.20_f32;

            let r = (base_r + 114.0_f32 * w1 + 158.0_f32 * w2).clamp(0.0_f32, 255.0_f32) as u8;
            let g = (base_g + 138.0_f32 * w1 + 124.0_f32 * w2).clamp(0.0_f32, 255.0_f32) as u8;
            let b = (base_b + 210.0_f32 * w1 + 196.0_f32 * w2).clamp(0.0_f32, 255.0_f32) as u8;
            canvas.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }

    // 36 颗确定性微星尘（按固定哈希布置，柔和点缀夜空且无时间抖动）
    for i in 0..36u32 {
        let hx = i.wrapping_mul(2_654_435_761) ^ 0x517c_c1b7;
        let hy = i.wrapping_mul(1_597_334_677) ^ 0x9e37_79b9;
        let hb = i.wrapping_mul(2_246_822_519) ^ 0x85eb_ca6b;
        let sx = ((hx & 0xffff) as f32 / 65535.0_f32) * (wf - 8.0_f32) + 4.0_f32;
        let sy = ((hy & 0xffff) as f32 / 65535.0_f32) * (hf - 8.0_f32) + 4.0_f32;
        let rad = 0.8_f32 + ((hb & 0xff) as f32 / 255.0_f32) * 1.1_f32;
        let alpha = 42u8.saturating_add(((hb >> 8) & 0x3f) as u8);
        let col = if i % 3 == 0 {
            [188, 174, 255, alpha]
        } else {
            [234, 236, 255, alpha]
        };
        board_raster_ellipse(
            canvas,
            sx - rad,
            sy - rad,
            rad * 2.0_f32,
            rad * 2.0_f32,
            col,
            [0, 0, 0, 0],
            0.0_f32,
        );
    }
}

fn board_raster_filled_rect(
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
    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, h, 0.0_f32);
    for y in min_y..max_y {
        for x in min_x..max_x {
            board_blend_pixel(canvas.get_pixel_mut(x, y), color, 1.0_f32);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn board_raster_rounded_rect(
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
    let has_fill = fill[3] > 0;
    let has_stroke = stroke[3] > 0 && stroke_width > 0.05_f32;
    if !has_fill && !has_stroke {
        return;
    }
    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, h, 2.0_f32);
    let cx = x0 + w * 0.5_f32;
    let cy = y0 + h * 0.5_f32;
    let hw = w * 0.5_f32;
    let hh = h * 0.5_f32;

    for y in min_y..max_y {
        let py = y as f32 + 0.5_f32;
        for x in min_x..max_x {
            let px = x as f32 + 0.5_f32;
            let d = board_sdf_rounded_box(px, py, cx, cy, hw, hh, radius);
            if d > 1.0_f32 {
                continue;
            }
            let fill_cov = (0.5_f32 - d).clamp(0.0_f32, 1.0_f32);
            if has_fill && fill_cov > 0.0_f32 {
                board_blend_pixel(canvas.get_pixel_mut(x, y), fill, fill_cov);
            }
            if has_stroke {
                let inner_cov = (0.5_f32 - (d + stroke_width)).clamp(0.0_f32, 1.0_f32);
                let stroke_cov = (fill_cov - inner_cov).clamp(0.0_f32, 1.0_f32);
                if stroke_cov > 0.0_f32 {
                    board_blend_pixel(canvas.get_pixel_mut(x, y), stroke, stroke_cov);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn board_raster_glass_card(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    radius: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_width: f32,
    opacity: f32,
    scale: f32,
) {
    // 外散柔和阴影
    let shadow_spread = (5.0_f32 * scale).clamp(2.0_f32, 12.0_f32);
    board_raster_rounded_rect(
        canvas,
        x0 - shadow_spread * 0.4_f32,
        y0 + shadow_spread * 0.45_f32,
        w + shadow_spread * 0.8_f32,
        h + shadow_spread * 0.8_f32,
        radius + shadow_spread * 0.4_f32,
        board_mul_alpha([6, 8, 28, 62], opacity),
        [0, 0, 0, 0],
        0.0_f32,
    );

    // 玻璃主体与描边
    board_raster_rounded_rect(canvas, x0, y0, w, h, radius, fill, stroke, stroke_width);

    // 上半部柔和光泽反光带（上亮下淡，限制在圆角矩形内部）
    let sheen_h = (h * 0.42_f32).max(2.0_f32);
    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, sheen_h, 1.0_f32);
    let cx = x0 + w * 0.5_f32;
    let cy = y0 + h * 0.5_f32;
    let hw = w * 0.5_f32;
    let hh = h * 0.5_f32;
    for y in min_y..max_y {
        let py = y as f32 + 0.5_f32;
        let t = ((py - y0) / sheen_h).clamp(0.0_f32, 1.0_f32);
        let sheen_cov = (1.0_f32 - t) * (1.0_f32 - t) * 0.14_f32 * opacity;
        if sheen_cov <= 0.002_f32 {
            continue;
        }
        for x in min_x..max_x {
            let px = x as f32 + 0.5_f32;
            let d = board_sdf_rounded_box(px, py, cx, cy, hw, hh, radius);
            if d < 0.0_f32 {
                board_blend_pixel(canvas.get_pixel_mut(x, y), [255, 255, 255, 255], sheen_cov);
            }
        }
    }

    // 顶部 1.5px 珠光内高光线
    let inset = radius.min(w * 0.32_f32);
    if w > inset * 2.0_f32 + 2.0_f32 {
        board_raster_segment(
            canvas,
            x0 + inset,
            y0 + (1.2_f32 * scale).clamp(1.0_f32, 2.5_f32),
            x0 + w - inset,
            y0 + (1.2_f32 * scale).clamp(1.0_f32, 2.5_f32),
            (1.3_f32 * scale).clamp(1.0_f32, 2.5_f32),
            board_mul_alpha([255, 255, 255, 92], opacity),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn board_raster_ellipse(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_width: f32,
) {
    let has_fill = fill[3] > 0;
    let has_stroke = stroke[3] > 0 && stroke_width > 0.05_f32;
    if !has_fill && !has_stroke {
        return;
    }
    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, h, 2.0_f32);
    let cx = x0 + w * 0.5_f32;
    let cy = y0 + h * 0.5_f32;
    let rx = (w * 0.5_f32).max(0.5_f32);
    let ry = (h * 0.5_f32).max(0.5_f32);

    for y in min_y..max_y {
        let dy = (y as f32 + 0.5_f32 - cy) / ry;
        let gy = dy / ry;
        for x in min_x..max_x {
            let dx = (x as f32 + 0.5_f32 - cx) / rx;
            let gx = dx / rx;
            let norm = (dx * dx + dy * dy).sqrt();
            let grad = (gx * gx + gy * gy).sqrt();
            // 梯度归一化距离：正圆处处精确，椭圆边界均匀 1px 抗锯齿
            let dist_px = if grad > 1e-6_f32 {
                (norm - 1.0_f32) * norm / grad
            } else {
                -rx.min(ry)
            };
            if dist_px > 1.0_f32 {
                continue;
            }
            let fill_cov = (0.5_f32 - dist_px).clamp(0.0_f32, 1.0_f32);
            if has_fill && fill_cov > 0.0_f32 {
                board_blend_pixel(canvas.get_pixel_mut(x, y), fill, fill_cov);
            }
            if has_stroke {
                let inner_cov = (0.5_f32 - (dist_px + stroke_width)).clamp(0.0_f32, 1.0_f32);
                let stroke_cov = (fill_cov - inner_cov).clamp(0.0_f32, 1.0_f32);
                if stroke_cov > 0.0_f32 {
                    board_blend_pixel(canvas.get_pixel_mut(x, y), stroke, stroke_cov);
                }
            }
        }
    }
}

/// 圆头抗锯齿线段光栅化原语。
fn board_raster_segment(
    canvas: &mut image::RgbaImage,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    width: f32,
    color: [u8; 4],
) {
    if color[3] == 0 || width <= 0.05_f32 {
        return;
    }
    let half_w = width * 0.5_f32;
    let min_x = ax.min(bx);
    let max_x = ax.max(bx);
    let min_y = ay.min(by);
    let max_y = ay.max(by);
    let (xs, ys, xe, ye) = board_pixel_bounds(
        canvas,
        min_x,
        min_y,
        (max_x - min_x).max(1.0_f32),
        (max_y - min_y).max(1.0_f32),
        half_w + 1.5_f32,
    );
    for y in ys..ye {
        let py = y as f32 + 0.5_f32;
        for x in xs..xe {
            let px = x as f32 + 0.5_f32;
            let dist = board_dist_point_to_segment(px, py, ax, ay, bx, by);
            let cov = (half_w + 0.5_f32 - dist).clamp(0.0_f32, 1.0_f32);
            if cov > 0.0_f32 {
                board_blend_pixel(canvas.get_pixel_mut(x, y), color, cov);
            }
        }
    }
}

/// 两端柔和淡出的抗锯齿水平分割线。
fn board_raster_divider_faded(
    canvas: &mut image::RgbaImage,
    x0: f32,
    cy: f32,
    w: f32,
    thickness: f32,
    color: [u8; 4],
) {
    if color[3] == 0 || w <= 0.5_f32 {
        return;
    }
    let half_h = thickness * 0.5_f32;
    let (min_x, min_y, max_x, max_y) =
        board_pixel_bounds(canvas, x0, cy - half_h, w, thickness, 1.0_f32);
    for y in min_y..max_y {
        let dy = (y as f32 + 0.5_f32 - cy).abs();
        let v_cov = (half_h + 0.5_f32 - dy).clamp(0.0_f32, 1.0_f32);
        if v_cov <= 0.0_f32 {
            continue;
        }
        for x in min_x..max_x {
            let t = ((x as f32 + 0.5_f32 - x0) / w).clamp(0.0_f32, 1.0_f32);
            let fade = (t * std::f32::consts::PI).sin().powf(0.45_f32);
            board_blend_pixel(canvas.get_pixel_mut(x, y), color, v_cov * fade);
        }
    }
}

/// 边法向 SDF 抗锯齿三角形填充。
fn board_raster_triangle_aa(
    canvas: &mut image::RgbaImage,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    color: [u8; 4],
) {
    if color[3] == 0 {
        return;
    }
    let cross = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    if cross.abs() < 1e-4_f32 {
        return;
    }
    let sign = cross.signum();
    let len0 = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt().max(1e-4_f32);
    let len1 = ((c.0 - b.0).powi(2) + (c.1 - b.1).powi(2)).sqrt().max(1e-4_f32);
    let len2 = ((a.0 - c.0).powi(2) + (a.1 - c.1).powi(2)).sqrt().max(1e-4_f32);

    let min_x = a.0.min(b.0).min(c.0);
    let max_x = a.0.max(b.0).max(c.0);
    let min_y = a.1.min(b.1).min(c.1);
    let max_y = a.1.max(b.1).max(c.1);
    let (xs, ys, xe, ye) =
        board_pixel_bounds(canvas, min_x, min_y, max_x - min_x, max_y - min_y, 1.5_f32);

    for y in ys..ye {
        let py = y as f32 + 0.5_f32;
        for x in xs..xe {
            let px = x as f32 + 0.5_f32;
            let d0 = ((px - a.0) * (b.1 - a.1) - (py - a.1) * (b.0 - a.0)) * (-sign) / len0;
            let d1 = ((px - b.0) * (c.1 - b.1) - (py - b.1) * (c.0 - b.0)) * (-sign) / len1;
            let d2 = ((px - c.0) * (a.1 - c.1) - (py - c.1) * (a.0 - c.0)) * (-sign) / len2;
            let sdf_inside = d0.min(d1).min(d2);
            let cov = (sdf_inside + 0.5_f32).clamp(0.0_f32, 1.0_f32);
            if cov > 0.0_f32 {
                board_blend_pixel(canvas.get_pixel_mut(x, y), color, cov);
            }
        }
    }
}

/// 预乘 Alpha 双线性插值采样（消除半透明图像缩放黑边）。
#[inline]
fn board_sample_rgba_bilinear(src: &image::RgbaImage, sx: f32, sy: f32) -> [u8; 4] {
    let sw = src.width();
    let sh = src.height();
    if sw == 1 && sh == 1 {
        return src.get_pixel(0, 0).0;
    }
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    let cx = sx.clamp(0.0_f32, max_x);
    let cy = sy.clamp(0.0_f32, max_y);
    let x0 = cx.floor() as u32;
    let y0 = cy.floor() as u32;
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let fx = cx - x0 as f32;
    let fy = cy - y0 as f32;

    let w00 = (1.0_f32 - fx) * (1.0_f32 - fy);
    let w10 = fx * (1.0_f32 - fy);
    let w01 = (1.0_f32 - fx) * fy;
    let w11 = fx * fy;

    let p00 = src.get_pixel(x0, y0).0;
    let p10 = src.get_pixel(x1, y0).0;
    let p01 = src.get_pixel(x0, y1).0;
    let p11 = src.get_pixel(x1, y1).0;

    let a00 = p00[3] as f32 * w00;
    let a10 = p10[3] as f32 * w10;
    let a01 = p01[3] as f32 * w01;
    let a11 = p11[3] as f32 * w11;
    let out_a = a00 + a10 + a01 + a11;
    if out_a <= 1e-4_f32 {
        return [0, 0, 0, 0];
    }

    let r = (p00[0] as f32 * a00 + p10[0] as f32 * a10 + p01[0] as f32 * a01 + p11[0] as f32 * a11)
        / out_a;
    let g = (p00[1] as f32 * a00 + p10[1] as f32 * a10 + p01[1] as f32 * a01 + p11[1] as f32 * a11)
        / out_a;
    let b = (p00[2] as f32 * a00 + p10[2] as f32 * a10 + p01[2] as f32 * a01 + p11[2] as f32 * a11)
        / out_a;
    [
        r.round().clamp(0.0_f32, 255.0_f32) as u8,
        g.round().clamp(0.0_f32, 255.0_f32) as u8,
        b.round().clamp(0.0_f32, 255.0_f32) as u8,
        out_a.round().clamp(0.0_f32, 255.0_f32) as u8,
    ]
}

/// 等比 cover 裁切 + 双线性插值 + 圆角 SDF 抗锯齿图片贴图绘制。
#[allow(clippy::too_many_arguments)]
fn board_raster_image_cover_bilinear_rounded(
    canvas: &mut image::RgbaImage,
    src: &image::RgbaImage,
    x0: f32,
    y0: f32,
    rw: f32,
    rh: f32,
    radius: f32,
    opacity: f32,
) {
    let sw = src.width();
    let sh = src.height();
    if sw == 0 || sh == 0 || rw <= 0.5_f32 || rh <= 0.5_f32 {
        return;
    }
    let sw_f = sw as f32;
    let sh_f = sh as f32;
    let src_aspect = sw_f / sh_f;
    let dst_aspect = rw / rh;

    let (crop_x0, crop_y0, crop_w, crop_h) = if src_aspect > dst_aspect {
        let cw = (sh_f * dst_aspect).clamp(1.0_f32, sw_f);
        ((sw_f - cw) * 0.5_f32, 0.0_f32, cw, sh_f)
    } else {
        let ch = (sw_f / dst_aspect).clamp(1.0_f32, sh_f);
        (0.0_f32, (sh_f - ch) * 0.5_f32, sw_f, ch)
    };

    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, rw, rh, 1.0_f32);
    let cx = x0 + rw * 0.5_f32;
    let cy = y0 + rh * 0.5_f32;
    let hw = rw * 0.5_f32;
    let hh = rh * 0.5_f32;

    for y in min_y..max_y {
        let py = y as f32 + 0.5_f32;
        let v = ((py - y0) / rh).clamp(0.0_f32, 1.0_f32);
        let sy = crop_y0 + v * crop_h - 0.5_f32;
        for x in min_x..max_x {
            let px = x as f32 + 0.5_f32;
            let d = board_sdf_rounded_box(px, py, cx, cy, hw, hh, radius);
            let mask = (0.5_f32 - d).clamp(0.0_f32, 1.0_f32);
            if mask <= 0.001_f32 {
                continue;
            }
            let u = ((px - x0) / rw).clamp(0.0_f32, 1.0_f32);
            let sx = crop_x0 + u * crop_w - 0.5_f32;
            let sampled = board_sample_rgba_bilinear(src, sx, sy);
            board_blend_pixel(canvas.get_pixel_mut(x, y), sampled, mask * opacity);
        }
    }
}

/// 优雅月光玻璃占位卡（当图片节点缺少本地原图源时绘制）。
#[allow(clippy::too_many_arguments)]
fn board_raster_image_glass_placeholder(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    rw: f32,
    rh: f32,
    radius: f32,
    opacity: f32,
    scale: f32,
    label: &str,
) {
    board_raster_glass_card(
        canvas,
        x0,
        y0,
        rw,
        rh,
        radius.max(8.0_f32 * scale),
        board_mul_alpha([30, 34, 68, 220], opacity),
        board_mul_alpha([196, 202, 248, 128], opacity),
        (1.4_f32 * scale).clamp(1.0_f32, 2.5_f32),
        opacity,
        scale,
    );

    // 极淡对角琉璃光丝
    let pad = (12.0_f32 * scale).min(rw * 0.2_f32).min(rh * 0.2_f32);
    let guide_col = board_mul_alpha([176, 188, 246, 46], opacity);
    board_raster_segment(
        canvas,
        x0 + pad,
        y0 + pad,
        x0 + rw - pad,
        y0 + rh - pad,
        (1.0_f32 * scale).clamp(0.8_f32, 1.8_f32),
        guide_col,
    );
    board_raster_segment(
        canvas,
        x0 + rw - pad,
        y0 + pad,
        x0 + pad,
        y0 + rh - pad,
        (1.0_f32 * scale).clamp(0.8_f32, 1.8_f32),
        guide_col,
    );

    // 中央迷你相框 + 新月与远山图标
    let icon_w = (rw * 0.28_f32).clamp(24.0_f32, 86.0_f32).min(rw * 0.65_f32);
    let icon_h = (icon_w * 0.72_f32).min(rh * 0.45_f32);
    let ix = x0 + (rw - icon_w) * 0.5_f32;
    let iy = y0 + (rh - icon_h) * 0.44_f32;
    let accent = board_mul_alpha([164, 184, 255, 190], opacity);
    board_raster_rounded_rect(
        canvas,
        ix,
        iy,
        icon_w,
        icon_h,
        (icon_h * 0.16_f32).max(3.0_f32),
        board_mul_alpha([44, 50, 96, 148], opacity),
        accent,
        (1.4_f32 * scale).clamp(1.0_f32, 2.4_f32),
    );
    let moon_r = (icon_h * 0.14_f32).max(2.0_f32);
    board_raster_ellipse(
        canvas,
        ix + icon_w * 0.70_f32 - moon_r,
        iy + icon_h * 0.28_f32 - moon_r,
        moon_r * 2.0_f32,
        moon_r * 2.0_f32,
        board_mul_alpha([236, 224, 255, 215], opacity),
        [0, 0, 0, 0],
        0.0_f32,
    );
    board_raster_triangle_aa(
        canvas,
        (ix + icon_w * 0.14_f32, iy + icon_h * 0.84_f32),
        (ix + icon_w * 0.42_f32, iy + icon_h * 0.42_f32),
        (ix + icon_w * 0.68_f32, iy + icon_h * 0.84_f32),
        board_mul_alpha([142, 166, 255, 170], opacity),
    );
    board_raster_triangle_aa(
        canvas,
        (ix + icon_w * 0.46_f32, iy + icon_h * 0.84_f32),
        (ix + icon_w * 0.68_f32, iy + icon_h * 0.52_f32),
        (ix + icon_w * 0.88_f32, iy + icon_h * 0.84_f32),
        board_mul_alpha([185, 164, 245, 185], opacity),
    );

    if !label.trim().is_empty() && rh >= 48.0_f32 {
        let text_y = iy + icon_h + (8.0_f32 * scale).max(4.0_f32);
        let avail_h = (y0 + rh - text_y - 6.0_f32).max(0.0_f32);
        if avail_h >= 10.0_f32 {
            board_raster_text_block(
                canvas,
                label.trim(),
                x0 + 10.0_f32 * scale,
                text_y,
                (rw - 20.0_f32 * scale).max(8.0_f32),
                avail_h,
                (13.0_f32 * scale).clamp(8.0_f32, 22.0_f32),
                board_mul_alpha([214, 218, 246, 210], opacity),
                true,
                false,
            );
        }
    }
}

/// 精致月光玻璃分镜便签卡（含顶部渐变装饰条 + 内嵌文本渲染）。
#[allow(clippy::too_many_arguments)]
fn board_raster_note_card(
    canvas: &mut image::RgbaImage,
    x0: f32,
    y0: f32,
    rw: f32,
    rh: f32,
    radius: f32,
    color: [u8; 4],
    opacity: f32,
    scale: f32,
    body: &str,
) {
    board_raster_glass_card(
        canvas,
        x0,
        y0,
        rw,
        rh,
        radius,
        board_mul_alpha(color, opacity),
        board_mul_alpha([228, 224, 255, 124], opacity),
        (1.2_f32 * scale).clamp(1.0_f32, 2.5_f32),
        opacity,
        scale,
    );

    // 顶部渐变色条（长春花蓝 → 薰衣草紫）
    let bar_x = x0 + (radius * 0.65_f32).max(6.0_f32 * scale);
    let bar_y = y0 + (4.5_f32 * scale).max(3.0_f32);
    let bar_w = (rw - (bar_x - x0) * 2.0_f32).max(4.0_f32);
    let bar_h = (4.0_f32 * scale).clamp(2.0_f32, 8.0_f32);
    let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, bar_x, bar_y, bar_w, bar_h, 0.5_f32);
    let bcx = bar_x + bar_w * 0.5_f32;
    let bcy = bar_y + bar_h * 0.5_f32;
    for y in min_y..max_y {
        let py = y as f32 + 0.5_f32;
        for x in min_x..max_x {
            let px = x as f32 + 0.5_f32;
            let d = board_sdf_rounded_box(px, py, bcx, bcy, bar_w * 0.5_f32, bar_h * 0.5_f32, bar_h * 0.5_f32);
            let cov = (0.5_f32 - d).clamp(0.0_f32, 1.0_f32);
            if cov > 0.0_f32 {
                let t = ((px - bar_x) / bar_w).clamp(0.0_f32, 1.0_f32);
                let col = [
                    (142.0_f32 + 43.0_f32 * t).round() as u8,
                    (166.0_f32 - 2.0_f32 * t).round() as u8,
                    (255.0_f32 - 10.0_f32 * t).round() as u8,
                    (210.0_f32 * opacity).round() as u8,
                ];
                board_blend_pixel(canvas.get_pixel_mut(x, y), col, cov);
            }
        }
    }

    let pad = (12.0_f32 * scale).max(6.0_f32);
    let text_top = bar_y + bar_h + (6.0_f32 * scale).max(4.0_f32);
    let avail_w = (rw - pad * 2.0_f32).max(8.0_f32);
    let avail_h = (y0 + rh - text_top - pad * 0.7_f32).max(8.0_f32);
    board_raster_text_block(
        canvas,
        body,
        x0 + pad,
        text_top,
        avail_w,
        avail_h,
        (14.0_f32 * scale).clamp(8.0_f32, 26.0_f32),
        board_mul_alpha([242, 240, 255, 242], opacity),
        false,
        false,
    );
}

/// 渲染全部 5 类月光矢量贴纸（含抗锯齿线段与箭头）。
fn board_raster_sticker(
    canvas: &mut image::RgbaImage,
    kind: StickerKind,
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    tint: [u8; 4],
) {
    if tint[3] == 0 {
        return;
    }
    let cx = x0 + w * 0.5_f32;
    let cy = y0 + h * 0.5_f32;
    let rx = (w * 0.5_f32).max(1.0_f32);
    let ry = (h * 0.5_f32).max(1.0_f32);
    match kind {
        StickerKind::Sparkle4 => {
            // 柔和外光晕
            let halo_r = rx.min(ry) * 0.92_f32;
            board_raster_ellipse(
                canvas,
                cx - halo_r,
                cy - halo_r,
                halo_r * 2.0_f32,
                halo_r * 2.0_f32,
                board_mul_alpha(tint, 0.22_f32),
                [0, 0, 0, 0],
                0.0_f32,
            );
            let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, h, 1.0_f32);
            for y in min_y..max_y {
                let ny = ((y as f32 + 0.5_f32 - cy) / ry).abs();
                for x in min_x..max_x {
                    let nx = ((x as f32 + 0.5_f32 - cx) / rx).abs();
                    let val = nx.powf(0.55_f32) + ny.powf(0.55_f32);
                    if val <= 1.05_f32 {
                        let cov = ((1.05_f32 - val) / 0.08_f32).clamp(0.0_f32, 1.0_f32);
                        board_blend_pixel(canvas.get_pixel_mut(x, y), tint, cov);
                    }
                }
            }
            let core_r = (rx.min(ry) * 0.16_f32).max(1.5_f32);
            board_raster_ellipse(
                canvas,
                cx - core_r,
                cy - core_r,
                core_r * 2.0_f32,
                core_r * 2.0_f32,
                [255, 255, 255, tint[3]],
                [0, 0, 0, 0],
                0.0_f32,
            );
        }
        StickerKind::CrescentMoon => {
            let (min_x, min_y, max_x, max_y) = board_pixel_bounds(canvas, x0, y0, w, h, 1.5_f32);
            let r = rx.min(ry);
            let cut_cx = cx + r * 0.38_f32;
            let cut_cy = cy - r * 0.08_f32;
            let cut_r = r * 0.78_f32;
            for y in min_y..max_y {
                let py = y as f32 + 0.5_f32;
                for x in min_x..max_x {
                    let px = x as f32 + 0.5_f32;
                    let d_outer = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r;
                    let d_inner = cut_r - ((px - cut_cx).powi(2) + (py - cut_cy).powi(2)).sqrt();
                    let d = d_outer.max(d_inner);
                    if d <= 1.0_f32 {
                        let cov = (0.5_f32 - d).clamp(0.0_f32, 1.0_f32);
                        board_blend_pixel(canvas.get_pixel_mut(x, y), tint, cov);
                    }
                }
            }
        }
        StickerKind::Butterfly => {
            let wing_hi = [
                tint[0].saturating_add(28),
                tint[1].saturating_add(24),
                255,
                tint[3],
            ];
            for side in [-1.0_f32, 1.0_f32] {
                board_raster_triangle_aa(
                    canvas,
                    (cx, cy - ry * 0.12_f32),
                    (cx + side * rx * 0.96_f32, cy - ry * 0.85_f32),
                    (cx + side * rx * 0.76_f32, cy + ry * 0.14_f32),
                    wing_hi,
                );
                board_raster_triangle_aa(
                    canvas,
                    (cx, cy + ry * 0.08_f32),
                    (cx + side * rx * 0.70_f32, cy + ry * 0.20_f32),
                    (cx + side * rx * 0.42_f32, cy + ry * 0.88_f32),
                    board_mul_alpha(tint, 0.86_f32),
                );
            }
            board_raster_segment(
                canvas,
                cx,
                cy - ry * 0.46_f32,
                cx,
                cy + ry * 0.50_f32,
                (w.min(h) * 0.05_f32).clamp(1.6_f32, 4.0_f32),
                [250, 248, 255, tint[3]],
            );
        }
        StickerKind::FilmBadge => {
            board_raster_rounded_rect(
                canvas,
                x0,
                y0,
                w,
                h,
                (w.min(h) * 0.18_f32).max(3.0_f32),
                [24, 28, 54, tint[3]],
                tint,
                (w.min(h) * 0.06_f32).max(1.2_f32),
            );
            let hole_w = (w * 0.12_f32).max(2.0_f32);
            let hole_h = (h * 0.14_f32).max(2.0_f32);
            for row in 0..3 {
                let hy = y0 + h * (0.18_f32 + row as f32 * 0.28_f32);
                board_raster_filled_rect(canvas, x0 + w * 0.08_f32, hy, hole_w, hole_h, tint);
                board_raster_filled_rect(
                    canvas,
                    x0 + w - w * 0.08_f32 - hole_w,
                    hy,
                    hole_w,
                    hole_h,
                    tint,
                );
            }
            board_raster_triangle_aa(
                canvas,
                (cx - rx * 0.18_f32, cy - ry * 0.32_f32),
                (cx + rx * 0.34_f32, cy),
                (cx - rx * 0.18_f32, cy + ry * 0.32_f32),
                tint,
            );
        }
        StickerKind::ArrowRight => {
            let shaft_h = (h * 0.22_f32).max(2.0_f32);
            let start_x = x0 + w * 0.08_f32;
            let head_x = x0 + w * 0.60_f32;
            let tip_x = x0 + w * 0.94_f32;
            board_raster_segment(canvas, start_x, cy, head_x, cy, shaft_h, tint);
            board_raster_triangle_aa(
                canvas,
                (head_x - shaft_h * 0.2_f32, y0 + h * 0.14_f32),
                (tip_x, cy),
                (head_x - shaft_h * 0.2_f32, y0 + h * 0.86_f32),
                tint,
            );
        }
    }
}

/// 纯 Rust 安全文字光栅器：ASCII 走完整 5×7 位图字形，CJK / 其它字符走等比双层圆角字形条块，支持自动折行与对齐。
#[allow(clippy::too_many_arguments)]
fn board_raster_text_block(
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
    if text.trim().is_empty() || color[3] == 0 || w <= 2.0_f32 || h <= 2.0_f32 {
        return;
    }
    let scale = (font_size / 7.0_f32).clamp(1.0_f32, 14.0_f32);
    let glyph_w = 5.0_f32 * scale;
    let glyph_h = 7.0_f32 * scale;
    let advance_ascii = 6.0_f32 * scale;
    let advance_wide = 7.6_f32 * scale;
    let line_step = (glyph_h * 1.42_f32).max(10.0_f32);

    // 按显式换行与可用宽度拆行
    let mut wrapped_lines: Vec<String> = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            wrapped_lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut line_w = 0.0_f32;
        for ch in raw_line.chars() {
            let adv = if ch.is_ascii() {
                advance_ascii
            } else {
                advance_wide
            };
            if !current.is_empty() && line_w + adv > w {
                wrapped_lines.push(std::mem::take(&mut current));
                line_w = 0.0_f32;
            }
            current.push(ch);
            line_w += adv;
        }
        if !current.is_empty() {
            wrapped_lines.push(current);
        }
    }

    let max_y = y0 + h;
    let mut cur_y = y0 + 2.0_f32;

    for line in &wrapped_lines {
        if cur_y + glyph_h * 0.5_f32 > max_y {
            break;
        }
        let line_width: f32 = line
            .chars()
            .map(|ch| {
                if ch.is_ascii() {
                    advance_ascii
                } else {
                    advance_wide
                }
            })
            .sum::<f32>()
            .min(w);
        let mut cur_x = if align_center {
            x0 + ((w - line_width) * 0.5_f32).max(0.0_f32)
        } else {
            x0 + 2.0_f32
        };
        let max_x = x0 + w;

        for ch in line.chars() {
            let adv = if ch.is_ascii() {
                advance_ascii
            } else {
                advance_wide
            };
            if cur_x + adv * 0.45_f32 > max_x {
                break;
            }
            if ch.is_ascii() {
                if let Some(rows) = board_bitmap_5x7(ch.to_ascii_uppercase()) {
                    let px_w = (scale * if bold { 1.22_f32 } else { 1.0_f32 }).max(1.0_f32);
                    let px_h = scale.max(1.0_f32);
                    for (ry, bits) in rows.iter().enumerate() {
                        for rx in 0..5u8 {
                            if (*bits >> (4 - rx)) & 1 == 1 {
                                board_raster_filled_rect(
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
                // 非 ASCII（汉字/全角标点）：绘制双层圆角结构字块，保留清晰排版节奏
                let bw = (glyph_w * 1.18_f32).min((max_x - cur_x).max(1.0_f32));
                let bh = (glyph_h * if bold { 0.84_f32 } else { 0.72_f32 }).max(2.0_f32);
                let by = cur_y + (glyph_h - bh) * 0.5_f32;
                let corner = (scale * 0.85_f32).max(1.0_f32);
                board_raster_rounded_rect(
                    canvas,
                    cur_x,
                    by,
                    bw,
                    bh,
                    corner,
                    board_mul_alpha(color, if bold { 0.88_f32 } else { 0.72_f32 }),
                    board_mul_alpha(color, 0.40_f32),
                    (scale * 0.35_f32).clamp(0.5_f32, 1.5_f32),
                );
                // 内部微亮横纹，模拟字形笔画呼吸感
                if bw >= 5.0_f32 && bh >= 5.0_f32 {
                    let bar_h = (bh * 0.16_f32).max(1.0_f32);
                    board_raster_filled_rect(
                        canvas,
                        cur_x + bw * 0.16_f32,
                        by + bh * 0.30_f32,
                        bw * 0.68_f32,
                        bar_h,
                        board_mul_alpha([255, 255, 255, color[3]], 0.22_f32),
                    );
                }
            }
            cur_x += adv;
        }
        cur_y += line_step;
    }
}

/// 精简 5×7 ASCII 位图字模（覆盖 A-Z / 0-9 / 常用标点符号）。
fn board_bitmap_5x7(ch: char) -> Option<[u8; 7]> {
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
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08],
        ':' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        _ => [0x00, 0x0E, 0x0E, 0x0E, 0x0E, 0x00, 0x00],
    };
    Some(rows)
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    #[test]
    fn default_state_and_export_frame_resolution_work() {
        let mut state = DesignBoardState::default();
        assert_eq!(state.left_tab, DesignLeftTab::Templates);
        assert_eq!(state.export_preset, FramePreset::Widescreen16x9);
        assert!(state.selected_frame_id.is_none());

        let mut doc = CanvasDoc::default();
        let created = doc.apply_template(DesignTemplate::MoonlightPoster);
        let first_frame = created[0].clone();
        // 模板会自动选中首个画板，故 resolve_export_frame_id 应自动命中
        assert_eq!(
            resolve_export_frame_id(&state, &doc).as_deref(),
            Some(first_frame.as_str())
        );

        // 显式指定一个不存在的画板 ID 时安全回退到选中画板
        state.selected_frame_id = Some("nonexistent-frame".to_owned());
        assert_eq!(
            resolve_export_frame_id(&state, &doc).as_deref(),
            Some(first_frame.as_str())
        );

        // 显式指定有效画板 ID 时优先返回该画板
        state.selected_frame_id = Some(first_frame.clone());
        assert_eq!(
            resolve_export_frame_id(&state, &doc).as_deref(),
            Some(first_frame.as_str())
        );
    }

    #[test]
    fn spawn_centered_node_places_and_selects_at_viewport_center() {
        let mut doc = CanvasDoc::default();
        let view = Viewport {
            offset: vec2(100.0_f32, 200.0_f32),
            zoom: 2.0_f32,
        };
        let stage = Rect::from_min_size(pos2(0.0_f32, 0.0_f32), vec2(800.0_f32, 600.0_f32));
        // 舞台中心 (400, 300) → 世界坐标 (100 + 200, 200 + 150) = (300, 350)
        let center = viewport_center_world(&view, Some(stage));
        assert!((center.x - 300.0_f32).abs() < 0.01_f32);
        assert!((center.y - 350.0_f32).abs() < 0.01_f32);

        let id = spawn_centered_node(
            &mut doc,
            &view,
            Some(stage),
            make_default_shape(DesignShape::Rect),
        );
        let node = doc.get_node(&id).expect("新节点应当写入文档");
        assert!(node.selected);
        assert!((node.rect().center().x - 300.0_f32).abs() < 0.01_f32);
        assert!((node.rect().center().y - 350.0_f32).abs() < 0.01_f32);
    }

    #[test]
    fn design_board_action_and_copy_stay_simplified_chinese() {
        let action = DesignBoardAction::SendStoryboardToVideo {
            items: vec![
                ("镜号 01".to_owned(), "job-1".to_owned(), "asset-1".to_owned()),
                ("镜号 02".to_owned(), "job-2".to_owned(), "asset-2".to_owned()),
            ],
        };
        if let DesignBoardAction::SendStoryboardToVideo { items } = action {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].2, "asset-1");
        } else {
            panic!("应当匹配 SendStoryboardToVideo");
        }

        let to_gallery = DesignBoardAction::ExportToGallery {
            title: "月光海报".to_owned(),
            width: 900,
            height: 1200,
        };
        assert_eq!(
            to_gallery,
            DesignBoardAction::ExportToGallery {
                title: "月光海报".to_owned(),
                width: 900,
                height: 1200,
            }
        );

        let to_video = DesignBoardAction::SendToVideo {
            title: "片头分镜卡".to_owned(),
            width: 1280,
            height: 720,
        };
        assert_eq!(
            to_video,
            DesignBoardAction::SendToVideo {
                title: "片头分镜卡".to_owned(),
                width: 1280,
                height: 720,
            }
        );

        assert_eq!(truncate_chars("月光视觉画册封面设计", 4), "月光视觉…");
        assert_eq!(truncate_chars("短标题", 6), "短标题");
    }

    #[test]
    fn render_board_to_png_produces_valid_png_magic_and_exact_dimensions() {
        let mut doc = CanvasDoc::default();
        doc.apply_template(DesignTemplate::MoonlightPoster);

        let png = render_board_to_png(&doc, 640, 480, &HashMap::new())
            .expect("软件光栅化应成功输出 PNG");
        assert!(png.len() > 64, "PNG 字节长度异常过短");
        assert_eq!(&png[..8], &PNG_MAGIC, "输出必须以标准 8 字节 PNG 魔数开头");

        let decoded = image::load_from_memory(&png)
            .expect("输出字节流必须可被标准 PNG 解码器无损解析")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (640, 480));
        // 核验存在真实绘制内容与不透明背景，非空白缓冲
        let sample = decoded.get_pixel(320, 240).0;
        assert_eq!(sample[3], 255);
        assert!(
            sample[0] > 0 || sample[1] > 0 || sample[2] > 0,
            "画布中心不应为全黑空像素: {sample:?}"
        );
    }

    #[test]
    fn render_board_to_png_composites_nodes_in_z_order_and_skips_hidden() {
        let mut doc = CanvasDoc::default();

        // 故意先插入高 z 绿色矩形，再插入低 z 红色底层矩形，验证渲染严格按 z 升序排序而非插入顺序
        let mut top_green = CanvasNode::shape(
            "top-green",
            DesignShape::Rect,
            [20, 230, 60, 255],
            [0, 0, 0, 0],
            vec2(80.0_f32, 80.0_f32),
            vec2(160.0_f32, 160.0_f32),
        )
        .with_corner_radius(0.0_f32);
        top_green.z = 20;
        doc.add_node(top_green);

        let mut base_red = CanvasNode::shape(
            "base-red",
            DesignShape::Rect,
            [235, 30, 40, 255],
            [0, 0, 0, 0],
            vec2(0.0_f32, 0.0_f32),
            vec2(320.0_f32, 320.0_f32),
        )
        .with_corner_radius(0.0_f32);
        base_red.z = 5;
        doc.add_node(base_red);

        // 更高 z 但不可见的蓝色矩形必须被跳过
        let mut hidden_blue = CanvasNode::shape(
            "hidden-blue",
            DesignShape::Rect,
            [20, 40, 250, 255],
            [0, 0, 0, 0],
            vec2(0.0_f32, 0.0_f32),
            vec2(320.0_f32, 320.0_f32),
        )
        .with_visible(false)
        .with_corner_radius(0.0_f32);
        hidden_blue.z = 40;
        doc.add_node(hidden_blue);

        // 右上角叠加一层 50% 透明度白色块验证透明度混合
        let mut semi_white = CanvasNode::shape(
            "semi-white",
            DesignShape::Rect,
            [255, 255, 255, 255],
            [0, 0, 0, 0],
            vec2(250.0_f32, 10.0_f32),
            vec2(60.0_f32, 60.0_f32),
        )
        .with_opacity(0.5_f32)
        .with_corner_radius(0.0_f32);
        semi_white.z = 25;
        doc.add_node(semi_white);

        let png = render_board_to_png(&doc, 320, 320, &HashMap::new())
            .expect("多节点合成应成功");
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (320, 320));

        // 重叠中心 (160, 160) 应为高 z 绿色（且未被隐藏蓝色盖住）
        let center = img.get_pixel(160, 160).0;
        assert!(
            center[1] > 210 && center[0] < 40 && center[2] < 80,
            "高 z 绿色应当覆盖低 z 红色且忽略隐藏蓝色，实际像素: {center:?}"
        );

        // 左上角 (24, 24) 仅低 z 红色覆盖
        let corner = img.get_pixel(24, 24).0;
        assert!(
            corner[0] > 215 && corner[1] < 50 && corner[2] < 60,
            "仅低 z 区域应为红色，实际像素: {corner:?}"
        );

        // 半透明白叠在红底上：(235+255)/2 ≈ 245, (30+255)/2 ≈ 142
        let blended = img.get_pixel(280, 40).0;
        assert!(
            blended[0] > 225 && (115..=170).contains(&blended[1]) && (120..=175).contains(&blended[2]),
            "50% 透明白色叠加红色底像素不符预期: {blended:?}"
        );
    }

    #[test]
    fn render_board_to_png_draws_image_source_cover_bilinear_and_glass_placeholder() {
        let mut doc = CanvasDoc::default();
        // 左右并排两张 256×256 图片节点，总包围盒 512×256
        doc.add_node(
            CanvasNode::image(
                "img-bound",
                "job-42",
                "asset-hero",
                vec2(0.0_f32, 0.0_f32),
                vec2(256.0_f32, 256.0_f32),
            )
            .with_corner_radius(12.0_f32),
        );
        doc.add_node(
            CanvasNode::image(
                "img-missing",
                "job-99",
                "asset-missing",
                vec2(256.0_f32, 0.0_f32),
                vec2(256.0_f32, 256.0_f32),
            )
            .with_label("待补分镜图")
            .with_corner_radius(12.0_f32),
        );

        // 构造 128×64（2:1 宽图）：左右 32px 边缘为纯红，中间 64×64 为纯翡翠青 [20, 224, 236, 255]
        // 等比 cover 进 256×256 正方形节点后，红边应被居中裁掉，节点内部完全为青色
        let mut src = image::RgbaImage::new(128, 64);
        for y in 0..64 {
            for x in 0..128 {
                let px = if (32..96).contains(&x) {
                    image::Rgba([20, 224, 236, 255])
                } else {
                    image::Rgba([240, 20, 20, 255])
                };
                src.put_pixel(x, y, px);
            }
        }
        let mut sources = HashMap::new();
        sources.insert("job-42:asset-hero".to_owned(), src);

        let png = render_board_to_png(&doc, 512, 256, &sources)
            .expect("含外部贴图节点的画板应渲染成功");
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (512, 256));

        // 左侧图片节点内部左右与中心像素均应命中等比 cover 后的纯青色（而非被拉伸的红边）
        for (px, py) in [(128, 128), (48, 128), (208, 128)] {
            let p = img.get_pixel(px, py).0;
            assert!(
                p[0] < 45 && p[1] > 205 && p[2] > 215 && p[3] == 255,
                "贴图节点像素 ({px},{py}) 应命中等比 cover 采样青色，实际: {p:?}"
            );
        }

        // 右侧缺失贴图节点应绘制月光玻璃占位卡（不透明，且明显区别于左侧青图）
        let placeholder_px = img.get_pixel(384, 128).0;
        assert_eq!(placeholder_px[3], 255);
        assert!(
            placeholder_px[2] > placeholder_px[0],
            "月光玻璃占位卡应偏冷蓝靛月光色系，实际: {placeholder_px:?}"
        );
    }

    #[test]
    fn render_board_to_png_clamps_dimensions_to_safe_bounds() {
        let doc = CanvasDoc::default();

        // 过小尺寸钳位至 256×256
        let tiny_png = render_board_to_png_vector(&doc, 32, 64)
            .expect("极小尺寸请求应自动钳位并成功输出");
        assert_eq!(&tiny_png[..8], &PNG_MAGIC);
        let tiny_img = image::load_from_memory(&tiny_png).unwrap().to_rgba8();
        assert_eq!(tiny_img.dimensions(), (BOARD_RENDER_MIN_EDGE, BOARD_RENDER_MIN_EDGE));

        // 过大尺寸钳位至 2048×2048
        let huge_png = render_board_to_png_vector(&doc, 4096, 3000)
            .expect("超大尺寸请求应安全钳位并成功输出");
        assert_eq!(&huge_png[..8], &PNG_MAGIC);
        let huge_img = image::load_from_memory(&huge_png).unwrap().to_rgba8();
        assert_eq!(huge_img.dimensions(), (BOARD_RENDER_MAX_EDGE, BOARD_RENDER_MAX_EDGE));

        // 验证月夜星光渐变底从上到下具有真实明度层次
        let top_px = tiny_img.get_pixel(128, 4).0;
        let bot_px = tiny_img.get_pixel(128, 250).0;
        assert_eq!(top_px[3], 255);
        assert_eq!(bot_px[3], 255);
        assert_ne!(top_px, bot_px, "月光背景渐变顶底像素应有层次过渡");
    }

    #[test]
    fn render_board_covers_all_elements_and_disk_gallery_helper() {
        let mut doc = CanvasDoc::default();
        doc.add_node(CanvasNode::frame(
            "f-main",
            "分镜封面",
            FramePreset::Widescreen16x9,
            [18, 20, 48, 255],
            vec2(0.0_f32, 0.0_f32),
        ));
        doc.add_node(CanvasNode::shape(
            "s-ellipse",
            DesignShape::Circle,
            [110, 224, 190, 210],
            [240, 240, 255, 180],
            vec2(40.0_f32, 40.0_f32),
            vec2(180.0_f32, 120.0_f32),
        ));
        doc.add_node(CanvasNode::shape(
            "s-divider",
            DesignShape::Divider,
            [185, 168, 255, 220],
            [185, 168, 255, 220],
            vec2(40.0_f32, 200.0_f32),
            vec2(360.0_f32, 24.0_f32),
        ));
        doc.add_node(CanvasNode::shape(
            "s-glass",
            DesignShape::GlassCard,
            [46, 50, 96, 180],
            [230, 226, 255, 150],
            vec2(40.0_f32, 240.0_f32),
            vec2(360.0_f32, 180.0_f32),
        ));
        doc.add_node(
            CanvasNode::text(
                "t-title",
                "MOONLIGHT 01\n月光分镜标题",
                36.0_f32,
                [246, 244, 255, 255],
                vec2(60.0_f32, 260.0_f32),
                vec2(320.0_f32, 120.0_f32),
            )
            .with_text_style(true, true),
        );
        doc.add_node(CanvasNode::note(
            "n-script",
            "SCENE 01 缓推镜头",
            [52, 46, 86, 238],
            vec2(440.0_f32, 240.0_f32),
            vec2(300.0_f32, 180.0_f32),
        ));
        doc.add_node(CanvasNode::sticker(
            "st-arrow",
            StickerKind::ArrowRight,
            [110, 224, 190, 240],
            vec2(440.0_f32, 80.0_f32),
            vec2(120.0_f32, 64.0_f32),
        ));
        doc.add_node(CanvasNode::sticker(
            "st-moon",
            StickerKind::CrescentMoon,
            [236, 224, 255, 245],
            vec2(600.0_f32, 80.0_f32),
            vec2(80.0_f32, 80.0_f32),
        ));
        doc.add_node(CanvasNode::image(
            "img-disk",
            "job-disk",
            "asset-gold",
            vec2(820.0_f32, 80.0_f32),
            vec2(360.0_f32, 360.0_f32),
        ));

        // 写入一张临时磁盘图库贴图并验证磁盘便捷封装能自动命中并光栅化
        let temp_root = std::env::temp_dir().join(format!(
            "dsh-design-board-test-{}",
            uuid::Uuid::new_v4()
        ));
        let asset_dir = temp_root.join("assets").join("job-disk");
        std::fs::create_dir_all(&asset_dir).expect("创建临时测试图库目录应成功");
        let gold_img = image::RgbaImage::from_pixel(32, 32, image::Rgba([244, 206, 92, 255]));
        gold_img
            .save(asset_dir.join("asset-gold.png"))
            .expect("保存测试贴图应成功");

        let state = DesignBoardState::default();
        let (title, target_w, target_h) = resolve_board_render_target(&state, &doc);
        assert_eq!(title, "分镜封面");
        assert_eq!((target_w, target_h), (1280, 720));

        let png = render_board_to_png_from_gallery_dir(&doc, 640, 360, Some(&temp_root), None)
            .expect("磁盘图库便捷版本应成功输出 PNG");
        let _ = std::fs::remove_dir_all(&temp_root);

        assert_eq!(&png[..8], &PNG_MAGIC);
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (640, 360));
        // 原图位于世界 (820..1180, 80..440)，按 0.5 缩放到 (410..590, 40..220)，中心 (500, 130) 应为金色
        let gold_px = img.get_pixel(500, 130).0;
        assert!(
            gold_px[0] > 225 && gold_px[1] > 185 && gold_px[2] < 120,
            "磁盘图库贴图像素应命中金色，实际: {gold_px:?}"
        );
    }
}
