//! 月光液态玻璃风格「可画式设计画板 / 分镜故事板」独立桌面端 UI 模块。
//!
//! 本模块与 `app.rs` 零耦合：只依赖 `crate::canvas` 与 `crate::theme`，
//! 通过 `DesignBoardAction` 将需要走 Core HTTP / 文件落盘 / 跳转视频工坊的动作回传给宿主。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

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
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

                // 左侧徽标与历史/视口控制
                let (sr, _) = ui.allocate_exact_size(vec2(16.0, 24.0), Sense::hover());
                theme::sparkle(ui.painter(), sr.center(), 6.0, theme::LAVENDER);
                ui.label(
                    RichText::new("月光设计画板")
                        .size(theme::text::SUBTITLE)
                        .strong()
                        .color(theme::INK),
                );
                ui.separator();

                let undo_label = if doc.can_undo() {
                    format!("撤销 {}", doc.undo_len())
                } else {
                    "撤销".to_owned()
                };
                if ui
                    .add_enabled(
                        doc.can_undo(),
                        egui::Button::new(
                            RichText::new(undo_label)
                                .size(theme::text::CAPTION)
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
                    format!("重做 {}", doc.redo_len())
                } else {
                    "重做".to_owned()
                };
                if ui
                    .add_enabled(
                        doc.can_redo(),
                        egui::Button::new(
                            RichText::new(redo_label)
                                .size(theme::text::CAPTION)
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

                if theme::pill_button(ui, "适应", false, vec2(48.0, 26.0))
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
                if theme::pill_button(ui, &format!("{zoom_pct}%"), false, vec2(48.0, 26.0))
                    .on_hover_text("点击重置缩放至 100%")
                    .clicked()
                {
                    view.zoom = 1.0;
                }

                if theme::pill_button(ui, "清空", false, vec2(46.0, 26.0))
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
                if theme::pill_button(ui, "+ 画板", false, vec2(52.0, 26.0)).clicked() {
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
                if theme::pill_button(ui, "+ 文字", false, vec2(52.0, 26.0)).clicked() {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_text("月光标题文字", 32.0, true, false),
                    );
                    *edited = true;
                    state.status_note = "已添加文字图层".to_owned();
                }
                if theme::pill_button(ui, "+ 形状", false, vec2(52.0, 26.0)).clicked() {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_shape(DesignShape::GlassCard),
                    );
                    *edited = true;
                    state.status_note = "已添加琉璃卡片形状".to_owned();
                }
                if theme::pill_button(ui, "+ 贴纸", false, vec2(52.0, 26.0)).clicked() {
                    spawn_centered_node(
                        doc,
                        view,
                        stage_rect,
                        make_default_sticker(StickerKind::Sparkle4),
                    );
                    *edited = true;
                    state.status_note = "已添加月光星芒贴纸".to_owned();
                }
                if theme::pill_button(ui, "+ 便签", false, vec2(52.0, 26.0))
                    .on_hover_text("添加分镜脚本便签")
                    .clicked()
                {
                    spawn_centered_node(doc, view, stage_rect, make_default_note());
                    *edited = true;
                    state.status_note = "已添加分镜脚本便签".to_owned();
                }

                ui.separator();

                // 右侧协同与输出操作
                if theme::pill_button(ui, "同步 Agent", false, vec2(74.0, 26.0))
                    .on_hover_text("将当前画布结构实时推送给 Core / MCP Agent")
                    .clicked()
                {
                    actions.push(DesignBoardAction::PushCanvasToCore);
                    state.status_note = "正在将画布同步给 Agent…".to_owned();
                }

                if theme::pill_button(ui, "拉取设计", false, vec2(66.0, 26.0))
                    .on_hover_text("从 Core 拉取 Agent 刚刚排好的最新画布方案")
                    .clicked()
                {
                    actions.push(DesignBoardAction::PullCanvasFromCore);
                    state.status_note = "正在拉取 Agent 最新设计…".to_owned();
                }

                let storyboard_seq = doc.storyboard_image_sequence();
                let sb_label = if storyboard_seq.is_empty() {
                    "送入视频".to_owned()
                } else {
                    format!("送入视频({})", storyboard_seq.len())
                };
                if theme::pill_button(
                    ui,
                    &sb_label,
                    !storyboard_seq.is_empty(),
                    vec2(72.0, 26.0),
                )
                .on_hover_text("按从上到下、从左到右镜号顺序把画布分镜图送入视频时间线")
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

                let can_export = !doc.items.is_empty();
                if theme::primary_button(ui, "导出 PNG", can_export, vec2(84.0, 26.0))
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
                1.0,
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
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(210, 212, 255, 68)),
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
                    painter.rect_stroke(cell, CornerRadius::same(3), Stroke::new(0.8, theme::LAVENDER), StrokeKind::Inside);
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
                    Stroke::new(1.5, theme::DIM),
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
                        if hovered { 1.5 } else { 1.0 },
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
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(214, 210, 255, 42)),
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
            ui.set_min_height((height - 22.0).max(320.0));
            let content_h = (height - 44.0).max(280.0);
            let layer_h = (content_h * 0.38).clamp(130.0, 260.0);
            let prop_h = (content_h - layer_h - 24.0).max(150.0);

            // ── 上半：图层栈列表 ──
            draw_layer_stack(ui, state, doc, layer_h, edited);

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            // ── 下半：属性检视器 ──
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

    let list_h = (max_h - 52.0).max(70.0);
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
                        Stroke::new(1.0, theme::ACCENT),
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
                    [rect.left_bottom() + vec2(4.0, -4.0), rect.right_top() + vec2(-4.0, 4.0)],
                    Stroke::new(1.4, theme::ERR),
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
                    if selected { 2.0 } else { 1.0 },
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
    let stroke = Stroke::new(1.2, color);
    painter.line_segment([c + vec2(-6.0, 0.0), c + vec2(-2.0, -3.5)], stroke);
    painter.line_segment([c + vec2(-2.0, -3.5), c + vec2(2.0, -3.5)], stroke);
    painter.line_segment([c + vec2(2.0, -3.5), c + vec2(6.0, 0.0)], stroke);
    painter.line_segment([c + vec2(-6.0, 0.0), c + vec2(-2.0, 3.5)], stroke);
    painter.line_segment([c + vec2(-2.0, 3.5), c + vec2(2.0, 3.5)], stroke);
    painter.line_segment([c + vec2(2.0, 3.5), c + vec2(6.0, 0.0)], stroke);
    if visible {
        painter.circle_filled(c, 1.8, color);
    } else {
        painter.line_segment([c + vec2(-5.5, 4.5), c + vec2(5.5, -4.5)], stroke);
    }
}

fn paint_lock_icon(painter: &egui::Painter, c: Pos2, locked: bool, color: Color32) {
    let body = Rect::from_center_size(c + vec2(0.0, 2.0), vec2(8.5, 6.0));
    if locked {
        painter.rect_filled(body, CornerRadius::same(1), color);
        painter.circle_stroke(c + vec2(0.0, -2.0), 2.8, Stroke::new(1.3, color));
    } else {
        painter.rect_stroke(body, CornerRadius::same(1), Stroke::new(1.1, color), StrokeKind::Inside);
        painter.line_segment(
            [c + vec2(-2.5, -1.0), c + vec2(-2.5, -4.2)],
            Stroke::new(1.1, color),
        );
        painter.line_segment(
            [c + vec2(-2.5, -4.2), c + vec2(1.5, -4.2)],
            Stroke::new(1.1, color),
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

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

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
            offset: vec2(100.0, 200.0),
            zoom: 2.0,
        };
        let stage = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        // 舞台中心 (400, 300) → 世界坐标 (100 + 200, 200 + 150) = (300, 350)
        let center = viewport_center_world(&view, Some(stage));
        assert!((center.x - 300.0).abs() < 0.01);
        assert!((center.y - 350.0).abs() < 0.01);

        let id = spawn_centered_node(
            &mut doc,
            &view,
            Some(stage),
            make_default_shape(DesignShape::Rect),
        );
        let node = doc.get_node(&id).expect("新节点应当写入文档");
        assert!(node.selected);
        assert!((node.rect().center().x - 300.0).abs() < 0.01);
        assert!((node.rect().center().y - 350.0).abs() < 0.01);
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
        assert_eq!(truncate_chars("月光视觉画册封面设计", 4), "月光视觉…");
        assert_eq!(truncate_chars("短标题", 6), "短标题");
    }
}
