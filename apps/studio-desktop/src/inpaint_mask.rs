//! 月光玻璃原生「局部涂抹重绘蒙版编辑器」。
//!
//! 供用户在云端生图或作品图库点开任意图片后，以画笔/橡皮擦原位涂抹需要 AI 修改的局部区域，
//! 实时叠映发光薰衣草紫蒙版纹理，并导出标准透明洞 PNG（OpenAI Inpaint 规范）或白底遮罩 PNG。

use std::io::Cursor;
use std::path::PathBuf;

use eframe::egui;
use egui::{Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2};
use image::{ImageBuffer, ImageFormat, Rgba};

/// 底层蒙版栅格最大边长（px）：按原图宽高比等比约束，兼顾精度与 60fps 流畅涂抹。
pub const MAX_MASK_EDGE: usize = 1024;
/// 画笔撤回栈最大步数。
pub const MAX_UNDO_STEPS: usize = 12;
/// 画笔半径下限（屏幕像素）。
pub const BRUSH_RADIUS_MIN: f32 = 8.0;
/// 画笔半径上限（屏幕像素）。
pub const BRUSH_RADIUS_MAX: f32 = 120.0;
/// 画笔默认半径（屏幕像素）。
pub const BRUSH_RADIUS_DEFAULT: f32 = 32.0;
/// 允许应用蒙版的最小已涂抹占比阈值。
pub const MIN_APPLY_RATIO: f32 = 0.001;

// ───────────────────────── 月光琉璃局部视觉 Token（与 theme.rs 对齐） ─────────────────────────

const INK: Color32 = Color32::from_rgb(244, 242, 255);
const DIM: Color32 = Color32::from_rgb(214, 210, 240);
const FAINT: Color32 = Color32::from_rgb(169, 166, 207);
const ACCENT: Color32 = Color32::from_rgb(142, 166, 255);
const LAVENDER: Color32 = Color32::from_rgb(185, 164, 245);
const VIOLET: Color32 = Color32::from_rgb(156, 124, 240);
const ERASER_WARM: Color32 = Color32::from_rgb(240, 186, 140);
const ERR_TEXT: Color32 = Color32::from_rgb(255, 148, 168);

const GLASS_PANEL: Color32 = Color32::from_rgba_premultiplied(18, 19, 44, 240);
const GLASS_BAR: Color32 = Color32::from_rgba_premultiplied(14, 15, 36, 204);
const GLASS_WELL: Color32 = Color32::from_rgba_premultiplied(10, 11, 26, 216);
const GLASS_BTN: Color32 = Color32::from_rgba_premultiplied(36, 36, 68, 146);
const GLASS_BTN_HOVER: Color32 = Color32::from_rgba_premultiplied(54, 54, 96, 184);
const EDGE_SOFT: Color32 = Color32::from_rgba_premultiplied(68, 66, 90, 82);
const EDGE_BRIGHT: Color32 = Color32::from_rgba_premultiplied(178, 172, 224, 180);

const RADIUS_MODAL: u8 = 20;
const RADIUS_BAR: u8 = 14;
const RADIUS_PILL: u8 = 11;

/// 局部涂抹重绘蒙版浮窗对外回报的用户动作。
#[derive(Clone, Debug, PartialEq)]
pub enum InpaintMaskAction {
    /// 用户确认应用当前蒙版，携带源图路径、已编码 PNG 字节及涂抹占比。
    ApplyMask {
        source_path: Option<PathBuf>,
        mask_png_bytes: Vec<u8>,
        painted_ratio: f32,
    },
    /// 用户取消或按 `Esc` 关闭浮窗。
    Close,
}

/// 局部涂抹重绘蒙版编辑器完整状态。
pub struct InpaintMaskState {
    pub open: bool,
    pub source_path: Option<PathBuf>,
    pub title: String,
    pub width: usize,
    pub height: usize,
    mask: Vec<u8>,
    undo_stack: Vec<Vec<u8>>,
    pub brush_radius_px: f32,
    pub erase_mode: bool,
    pub invert_output: bool,
    overlay_tex: Option<egui::TextureHandle>,
    dirty: bool,
    last_paint_uv: Option<(f32, f32)>,
    stroke_active: bool,
    painted_count: usize,
    last_error: Option<String>,
}

impl Default for InpaintMaskState {
    fn default() -> Self {
        Self {
            open: false,
            source_path: None,
            title: String::new(),
            width: 0,
            height: 0,
            mask: Vec::new(),
            undo_stack: Vec::new(),
            brush_radius_px: BRUSH_RADIUS_DEFAULT,
            erase_mode: false,
            invert_output: false,
            overlay_tex: None,
            dirty: false,
            last_paint_uv: None,
            stroke_active: false,
            painted_count: 0,
            last_error: None,
        }
    }
}

impl InpaintMaskState {
    /// 针对目标图片初始化并打开局部涂抹蒙版编辑器。
    ///
    /// 底层栅格分辨率按原图宽高比自动约束在最大边 `1024px` 以内，以保证 60fps 极速绘画体验。
    pub fn open_for_image(
        &mut self,
        title: String,
        source_path: Option<PathBuf>,
        img_width: usize,
        img_height: usize,
    ) {
        let (src_w, src_h) = if img_width == 0 && img_height == 0 {
            (512usize, 512usize)
        } else {
            (img_width.max(1), img_height.max(1))
        };
        let max_edge = src_w.max(src_h);
        let (w, h) = if max_edge > MAX_MASK_EDGE {
            let scale = MAX_MASK_EDGE as f64 / max_edge as f64;
            (
                ((src_w as f64 * scale).round() as usize).clamp(1, MAX_MASK_EDGE),
                ((src_h as f64 * scale).round() as usize).clamp(1, MAX_MASK_EDGE),
            )
        } else {
            (src_w, src_h)
        };

        self.open = true;
        self.title = title;
        self.source_path = source_path;
        self.width = w;
        self.height = h;
        self.mask = vec![0u8; w.saturating_mul(h)];
        self.undo_stack.clear();
        self.brush_radius_px = self.brush_radius_px.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        self.erase_mode = false;
        self.overlay_tex = None;
        self.dirty = true;
        self.last_paint_uv = None;
        self.stroke_active = false;
        self.painted_count = 0;
        self.last_error = None;
    }

    /// 标记一笔涂抹开始：将当前蒙版压入撤回栈（最多保留 12 步）。
    pub fn begin_stroke(&mut self) {
        if self.stroke_active || self.mask.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        self.stroke_active = true;
        self.last_paint_uv = None;
    }

    /// 标记当前一笔结束，清理连续插值锚点。
    pub fn end_stroke(&mut self) {
        self.stroke_active = false;
        self.last_paint_uv = None;
    }

    /// 清空全部已涂抹蒙版（保留撤回记录以便误触恢复）。
    pub fn clear_mask(&mut self) {
        self.last_paint_uv = None;
        self.stroke_active = false;
        self.last_error = None;
        if self.mask.is_empty() || self.painted_count == 0 {
            return;
        }
        self.push_undo_snapshot();
        self.mask.fill(0);
        self.painted_count = 0;
        self.dirty = true;
    }

    /// 反选涂抹区与保留区（保留撤回记录）。
    pub fn invert_mask(&mut self) {
        self.last_paint_uv = None;
        self.stroke_active = false;
        self.last_error = None;
        if self.mask.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        let mut count = 0usize;
        for px in &mut self.mask {
            if *px >= 128 {
                *px = 0;
            } else {
                *px = 255;
                count += 1;
            }
        }
        self.painted_count = count;
        self.dirty = true;
    }

    /// 撤回上一笔（或上一次清空/反选），成功返回 `true`。
    pub fn undo_stroke(&mut self) -> bool {
        self.last_paint_uv = None;
        self.stroke_active = false;
        self.last_error = None;
        let expected_len = self.width.saturating_mul(self.height);
        while let Some(prev) = self.undo_stack.pop() {
            if prev.len() == expected_len {
                self.painted_count = prev.iter().filter(|&&v| v >= 128).count();
                self.mask = prev;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    /// 是否存在可撤回的历史步骤。
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// 当前撤回栈深度（0..=12）。
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    /// 只读访问底层单通道蒙版栅格（`0` = 保留原图，`255` = 涂抹重绘区）。
    pub fn mask_bytes(&self) -> &[u8] {
        &self.mask
    }

    /// 已涂抹像素占比（`0.0..=1.0`）。
    pub fn painted_ratio(&self) -> f32 {
        let total = self.mask.len();
        if total == 0 {
            return 0.0;
        }
        (self.painted_count as f32 / total as f32).clamp(0.0, 1.0)
    }

    /// 在归一化画布坐标 `(u0, v0) -> (u1, v1)` 之间连续绘制一段无断点圆形笔触。
    ///
    /// - `radius_norm`：以画布长边为基准的归一化笔刷半径；
    /// - `erase`：`false` 为画笔涂抹（写入 `255`），`true` 为橡皮擦清除（写入 `0`）；
    /// - 若未提前调用 `begin_stroke()`，本方法会在实际修改像素前自动记录一步撤回快照。
    pub fn paint_segment(
        &mut self,
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
        radius_norm: f32,
        erase: bool,
    ) {
        if self.width == 0 || self.height == 0 || self.mask.len() != self.width.saturating_mul(self.height) {
            return;
        }
        if !u0.is_finite() || !v0.is_finite() || !u1.is_finite() || !v1.is_finite() || !radius_norm.is_finite() {
            return;
        }
        if radius_norm <= 0.0 {
            return;
        }

        let w = self.width;
        let h = self.height;
        let ref_edge = w.max(h) as f32;
        let radius_px = (radius_norm * ref_edge).max(0.5_f32);
        let radius_sq = radius_px * radius_px;

        let x0 = u0 * w as f32;
        let y0 = v0 * h as f32;
        let x1 = u1 * w as f32;
        let y1 = v1 * h as f32;

        // 整段包围盒完全处于画布之外时早退，避免空跑或写入无效撤回记录。
        let seg_min_x = x0.min(x1) - radius_px;
        let seg_max_x = x0.max(x1) + radius_px;
        let seg_min_y = y0.min(y1) - radius_px;
        let seg_max_y = y0.max(y1) + radius_px;
        if seg_max_x < 0.0 || seg_min_x > w as f32 || seg_max_y < 0.0 || seg_min_y > h as f32 {
            return;
        }

        // 将超长斜线段切分为紧凑子胶囊段，避免对角跨屏拖动时包围盒过大导致冗余像素遍历。
        let dx_total = x1 - x0;
        let dy_total = y1 - y0;
        let total_len = (dx_total * dx_total + dy_total * dy_total).sqrt();
        let max_chunk = (radius_px * 2.0).max(16.0);
        let chunks = if total_len > max_chunk {
            (total_len / max_chunk).ceil() as usize
        } else {
            1usize
        };

        let target: u8 = if erase { 0 } else { 255 };
        let mut auto_pushed = self.stroke_active;
        let mut changed = false;

        for step in 0..chunks {
            let t0 = step as f32 / chunks as f32;
            let t1 = (step + 1) as f32 / chunks as f32;
            let ax = x0 + dx_total * t0;
            let ay = y0 + dy_total * t0;
            let bx = x0 + dx_total * t1;
            let by = y0 + dy_total * t1;

            let min_x = (ax.min(bx) - radius_px).floor().max(0.0) as usize;
            let max_x = ((ax.max(bx) + radius_px).ceil() as isize).clamp(-1, w as isize - 1);
            let min_y = (ay.min(by) - radius_px).floor().max(0.0) as usize;
            let max_y = ((ay.max(by) + radius_px).ceil() as isize).clamp(-1, h as isize - 1);
            if max_x < min_x as isize || max_y < min_y as isize {
                continue;
            }
            let max_x = max_x as usize;
            let max_y = max_y as usize;

            let abx = bx - ax;
            let aby = by - ay;
            let ab_len_sq = abx * abx + aby * aby;

            for py in min_y..=max_y {
                let cy = py as f32 + 0.5;
                let row_offset = py * w;
                for px in min_x..=max_x {
                    let cx = px as f32 + 0.5;
                    let dist_sq = if ab_len_sq <= 1e-6 {
                        let ddx = cx - ax;
                        let ddy = cy - ay;
                        ddx * ddx + ddy * ddy
                    } else {
                        let proj = (((cx - ax) * abx + (cy - ay) * aby) / ab_len_sq).clamp(0.0, 1.0);
                        let nx = ax + abx * proj;
                        let ny = ay + aby * proj;
                        let ddx = cx - nx;
                        let ddy = cy - ny;
                        ddx * ddx + ddy * ddy
                    };

                    if dist_sq <= radius_sq {
                        let idx = row_offset + px;
                        let prev = self.mask[idx];
                        if prev != target {
                            if !auto_pushed {
                                self.push_undo_snapshot();
                                auto_pushed = true;
                            }
                            if prev < 128 && target >= 128 {
                                self.painted_count += 1;
                            } else if prev >= 128 && target < 128 {
                                self.painted_count = self.painted_count.saturating_sub(1);
                            }
                            self.mask[idx] = target;
                            changed = true;
                        }
                    }
                }
            }
        }

        if changed {
            self.dirty = true;
            self.last_error = None;
        }
    }

    /// 将当前蒙版编码为标准 RGBA PNG 字节流。
    ///
    /// - `invert_output = false`（OpenAI 透明蒙版）：保留区 `(0, 0, 0, 255)`，涂抹区 `(0, 0, 0, 0)`；
    /// - `invert_output = true`（白底/黑白遮罩）：保留区 `(0, 0, 0, 255)`，涂抹区 `(255, 255, 255, 255)`。
    pub fn encode_mask_png(&self) -> Result<Vec<u8>, String> {
        let expected_len = self.width.saturating_mul(self.height);
        if self.width == 0 || self.height == 0 || self.mask.len() != expected_len {
            return Err("蒙版画布尚未初始化，无法导出 PNG".to_owned());
        }
        let w = u32::try_from(self.width).map_err(|_| "蒙版宽度超出编码范围".to_owned())?;
        let h = u32::try_from(self.height).map_err(|_| "蒙版高度超出编码范围".to_owned())?;

        let mut rgba = Vec::with_capacity(expected_len.saturating_mul(4));
        if self.invert_output {
            for &v in &self.mask {
                if v >= 128 {
                    rgba.extend_from_slice(&[255, 255, 255, 255]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 0, 255]);
                }
            }
        } else {
            for &v in &self.mask {
                if v >= 128 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 0, 255]);
                }
            }
        }

        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_raw(w, h, rgba)
            .ok_or_else(|| "构建蒙版图像缓冲区失败".to_owned())?;
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .map_err(|err| format!("编码蒙版 PNG 失败：{err}"))?;
        Ok(out)
    }

    fn push_undo_snapshot(&mut self) {
        if self.mask.is_empty() {
            return;
        }
        if self.undo_stack.len() >= MAX_UNDO_STEPS {
            let excess = self.undo_stack.len() + 1 - MAX_UNDO_STEPS;
            self.undo_stack.drain(0..excess);
        }
        self.undo_stack.push(self.mask.clone());
    }

    /// 仅在 `dirty` 为真或纹理尚未建立时重建发光薰衣草紫蒙版叠加纹理，保持 60fps 零卡顿。
    fn ensure_overlay_texture(&mut self, ctx: &egui::Context) -> Option<&egui::TextureHandle> {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 || self.mask.len() != w.saturating_mul(h) {
            return None;
        }

        let size_matches = self
            .overlay_tex
            .as_ref()
            .is_some_and(|tex| tex.size() == [w, h]);
        if self.dirty || !size_matches {
            let mut pixels = vec![Color32::TRANSPARENT; w * h];
            let rim_color = Color32::from_rgba_unmultiplied(228, 210, 255, 236);
            let fill_base = Color32::from_rgba_unmultiplied(168, 134, 255, 136);
            let fill_stripe = Color32::from_rgba_unmultiplied(194, 166, 255, 154);

            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    let idx = row + x;
                    if self.mask[idx] < 128 {
                        continue;
                    }
                    let is_edge = (x > 0 && self.mask[idx - 1] < 128)
                        || (x + 1 < w && self.mask[idx + 1] < 128)
                        || (y > 0 && self.mask[idx - w] < 128)
                        || (y + 1 < h && self.mask[idx + w] < 128);
                    pixels[idx] = if is_edge {
                        rim_color
                    } else if (x + y) % 12 < 2 {
                        fill_stripe
                    } else {
                        fill_base
                    };
                }
            }

            let color_image = egui::ColorImage {
                size: [w, h],
                pixels,
            };
            if let Some(tex) = &mut self.overlay_tex {
                if tex.size() == [w, h] {
                    tex.set(color_image, egui::TextureOptions::LINEAR);
                } else {
                    *tex = ctx.load_texture(
                        "inpaint_mask_overlay",
                        color_image,
                        egui::TextureOptions::LINEAR,
                    );
                }
            } else {
                self.overlay_tex = Some(ctx.load_texture(
                    "inpaint_mask_overlay",
                    color_image,
                    egui::TextureOptions::LINEAR,
                ));
            }
            self.dirty = false;
        }

        self.overlay_tex.as_ref()
    }
}

/// 绘制月光深邃琉璃全屏「局部涂抹重绘蒙版」编辑器浮窗。
///
/// 当 `state.open == false` 时立即返回 `None`。
pub fn draw_inpaint_modal(
    ctx: &egui::Context,
    state: &mut InpaintMaskState,
    source_tex: Option<&egui::TextureHandle>,
) -> Option<InpaintMaskAction> {
    if !state.open {
        return None;
    }

    // 快捷键处理（Esc 关闭、[ / ] 调笔刷、Ctrl+Z 撤回、B/E 切换画笔与橡皮擦）
    let mut action: Option<InpaintMaskAction> = None;
    let keyboard_busy = ctx.wants_keyboard_input();
    ctx.input(|input| {
        if input.key_pressed(egui::Key::Escape) {
            action = Some(InpaintMaskAction::Close);
            return;
        }
        if keyboard_busy {
            return;
        }
        if input.key_pressed(egui::Key::OpenBracket) {
            state.brush_radius_px = (state.brush_radius_px - brush_step(state.brush_radius_px))
                .clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        }
        if input.key_pressed(egui::Key::CloseBracket) {
            state.brush_radius_px = (state.brush_radius_px + brush_step(state.brush_radius_px))
                .clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        }
        if input.modifiers.command && input.key_pressed(egui::Key::Z) {
            state.undo_stroke();
        } else if !input.modifiers.any() && input.key_pressed(egui::Key::B) {
            state.erase_mode = false;
        } else if !input.modifiers.any() && input.key_pressed(egui::Key::E) {
            state.erase_mode = true;
        }
    });

    if matches!(action, Some(InpaintMaskAction::Close)) {
        state.open = false;
        state.end_stroke();
        return action;
    }

    let screen = ctx.screen_rect();
    let modal_w = (screen.width() - 48.0).clamp(620.0, 1320.0).min(screen.width().max(320.0));
    let modal_h = (screen.height() - 48.0).clamp(480.0, 900.0).min(screen.height().max(280.0));
    let modal_rect = Rect::from_center_size(screen.center(), Vec2::new(modal_w, modal_h));

    // 1. 全屏月光暗房琉璃遮罩（拦截底层交互事件）
    egui::Area::new(egui::Id::new("inpaint_mask_backdrop_area"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            let painter = ui.painter();
            painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(8, 10, 26, 206));
            // 极柔和的双侧月光氛围晕光，衬托中央琉璃浮窗厚度
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.22, rect.top() + rect.height() * 0.16),
                rect.width().min(rect.height()) * 0.42,
                Color32::from_rgba_unmultiplied(128, 152, 255, 24),
            );
            painter.circle_filled(
                Pos2::new(rect.left() + rect.width() * 0.80, rect.top() + rect.height() * 0.82),
                rect.width().min(rect.height()) * 0.38,
                Color32::from_rgba_unmultiplied(172, 138, 248, 22),
            );
        });

    // 2. 中央月光琉璃主浮窗
    let modal_area = egui::Area::new(egui::Id::new("inpaint_mask_modal_area"))
        .order(egui::Order::Foreground)
        .fixed_pos(modal_rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(modal_rect.size());
            ui.set_max_size(modal_rect.size());

            paint_modal_glass_shell(ui.painter(), modal_rect);

            let inner = modal_rect.shrink2(Vec2::new(22.0, 18.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);

                // ── 顶栏：标题 + 已涂抹占比徽章 + 关闭按钮 ──
                let header_close = draw_header(ui, state);
                if header_close {
                    action = Some(InpaintMaskAction::Close);
                }

                // 顶栏细珠光分隔线
                let sep_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
                ui.painter().line_segment(
                    [sep_rect.left_center(), sep_rect.right_center()],
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(226, 220, 255, 36)),
                );

                // ── 工具栏 ──
                draw_toolbar(ui, state);

                // ── 中央交互画布（自适应占满剩余高度，为底栏精准留白） ──
                const FOOTER_HEIGHT: f32 = 54.0;
                const FOOTER_GAP: f32 = 12.0;
                let canvas_top = ui.cursor().top();
                let canvas_bottom = (inner.bottom() - FOOTER_HEIGHT - FOOTER_GAP).max(canvas_top + 140.0);
                let canvas_rect = Rect::from_min_max(
                    Pos2::new(inner.left(), canvas_top),
                    Pos2::new(inner.right(), canvas_bottom),
                );
                draw_interactive_canvas(ctx, ui, state, source_tex, canvas_rect);

                // ── 底栏：提示信息 + 取消 + 流光主按钮 ──
                let footer_rect = Rect::from_min_max(
                    Pos2::new(inner.left(), canvas_bottom + FOOTER_GAP),
                    inner.max,
                );
                if let Some(footer_action) = draw_footer(ctx, ui, state, footer_rect) {
                    action = Some(footer_action);
                }
            });
        });

    ctx.move_to_top(modal_area.response.layer_id);

    if let Some(ref act) = action {
        match act {
            InpaintMaskAction::Close | InpaintMaskAction::ApplyMask { .. } => {
                state.open = false;
                state.end_stroke();
            }
        }
    }

    action
}

// ───────────────────────── 内部 UI 绘制组件 ─────────────────────────

fn draw_header(ui: &mut egui::Ui, state: &InpaintMaskState) -> bool {
    let mut close_clicked = false;
    let ratio_pct = state.painted_ratio() * 100.0;
    let has_paint = state.painted_ratio() > MIN_APPLY_RATIO;

    ui.horizontal(|ui| {
        // 自绘四角星芒，避免 Windows 字体缺字显示方框
        let (star_rect, _) = ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
        paint_sparkle(ui.painter(), star_rect.center(), 8.5, LAVENDER);

        ui.label(
            egui::RichText::new("局部涂抹重绘蒙版")
                .size(18.0)
                .strong()
                .color(INK),
        );

        let clean_title = state.title.trim();
        if !clean_title.is_empty() {
            let short_title = truncate_chars(clean_title, 28);
            ui.label(
                egui::RichText::new(format!("· {short_title}"))
                    .size(13.0)
                    .color(DIM),
            );
        }

        if state.width > 0 && state.height > 0 {
            ui.label(
                egui::RichText::new(format!("{}×{}", state.width, state.height))
                    .size(12.0)
                    .color(FAINT),
            );
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // 关闭按钮（自绘交叉线，支持 Esc 快捷键）
            if draw_close_button(ui).clicked() {
                close_clicked = true;
            }

            ui.add_space(6.0);

            // 已涂抹占比状态胶囊
            let badge_text = if has_paint {
                format!("已涂抹 {ratio_pct:.1}%")
            } else {
                "已涂抹 0.0% · 待绘制".to_owned()
            };
            draw_status_badge(ui, &badge_text, has_paint);
        });
    });

    close_clicked
}

fn draw_toolbar(ui: &mut egui::Ui, state: &mut InpaintMaskState) {
    let frame = egui::Frame::new()
        .fill(GLASS_BAR)
        .corner_radius(CornerRadius::same(RADIUS_BAR))
        .stroke(Stroke::new(1.0_f32, EDGE_SOFT))
        .inner_margin(egui::Margin::symmetric(14, 10));

    frame.show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

            // 1. 画笔 / 橡皮擦切换胶囊
            if draw_pill_button(ui, "画笔", !state.erase_mode, ACCENT, Vec2::new(68.0, 30.0))
                .on_hover_text("涂抹需要 AI 重绘的局部区域（快捷键 B）")
                .clicked()
            {
                state.erase_mode = false;
            }
            if draw_pill_button(ui, "橡皮擦", state.erase_mode, ERASER_WARM, Vec2::new(76.0, 30.0))
                .on_hover_text("擦除多余的蒙版区域（快捷键 E）")
                .clicked()
            {
                state.erase_mode = true;
            }

            draw_toolbar_divider(ui);

            // 2. 笔刷粗细滑块（8..120px，支持 [ / ] 快速缩放）
            ui.label(egui::RichText::new("笔刷粗细").size(13.0).color(DIM));
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = 136.0;
                ui.visuals_mut().widgets.inactive.bg_fill =
                    Color32::from_rgba_unmultiplied(44, 42, 88, 190);
                ui.visuals_mut().widgets.hovered.bg_fill =
                    Color32::from_rgba_unmultiplied(142, 166, 255, 220);
                ui.visuals_mut().widgets.active.bg_fill = LAVENDER;
                ui.visuals_mut().selection.bg_fill = ACCENT;
                ui.add(
                    egui::Slider::new(
                        &mut state.brush_radius_px,
                        BRUSH_RADIUS_MIN..=BRUSH_RADIUS_MAX,
                    )
                    .fixed_decimals(0)
                    .suffix(" px"),
                )
                .on_hover_text("调节笔刷半径（快捷键 [ 缩小 / ] 放大）");
            });

            draw_toolbar_divider(ui);

            // 3. 撤回一笔 / 反选区域 / 清空蒙版
            let undo_label = if state.can_undo() {
                format!("撤回一笔 ({})", state.undo_depth())
            } else {
                "撤回一笔".to_owned()
            };
            if draw_glass_action_button(ui, &undo_label, state.can_undo(), Vec2::new(96.0, 30.0))
                .on_hover_text("撤回上一笔涂抹或蒙版操作，最多支持 12 步（快捷键 Ctrl+Z）")
                .clicked()
            {
                state.undo_stroke();
            }

            let has_canvas = !state.mask.is_empty();
            if draw_glass_action_button(ui, "反选区域", has_canvas, Vec2::new(82.0, 30.0))
                .on_hover_text("互换已涂抹重绘区与保留原图区")
                .clicked()
            {
                state.invert_mask();
            }

            let has_any_paint = state.painted_count > 0;
            if draw_glass_action_button(ui, "清空蒙版", has_any_paint, Vec2::new(82.0, 30.0))
                .on_hover_text("清除全部已涂抹区域")
                .clicked()
            {
                state.clear_mask();
            }

            draw_toolbar_divider(ui);

            // 4. 导出格式切换（透明蒙版 (OpenAI) / 白底遮罩）
            ui.label(egui::RichText::new("导出格式").size(13.0).color(DIM));
            if draw_pill_button(
                ui,
                "透明蒙版 (OpenAI)",
                !state.invert_output,
                VIOLET,
                Vec2::new(136.0, 30.0),
            )
            .on_hover_text("标准透明洞蒙版：涂抹区 alpha=0 供 AI 重绘，保留区 alpha=255")
            .clicked()
            {
                state.invert_output = false;
            }
            if draw_pill_button(
                ui,
                "白底遮罩",
                state.invert_output,
                VIOLET,
                Vec2::new(84.0, 30.0),
            )
            .on_hover_text("黑白遮罩模式：涂抹区纯白(255)供重绘，保留区纯黑(0)")
            .clicked()
            {
                state.invert_output = true;
            }
        });
    });
}

fn draw_interactive_canvas(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut InpaintMaskState,
    source_tex: Option<&egui::TextureHandle>,
    canvas_outer: Rect,
) {
    let response = ui.allocate_rect(canvas_outer, egui::Sense::click_and_drag());
    let painter = ui.painter();

    // 画布暗房凹槽外壳
    let well_radius = CornerRadius::same(RADIUS_BAR);
    painter.rect_filled(canvas_outer, well_radius, GLASS_WELL);
    painter.rect_stroke(
        canvas_outer,
        well_radius,
        Stroke::new(1.0_f32, EDGE_SOFT),
        StrokeKind::Inside,
    );

    // 计算保持原图宽高比的居中画布矩形
    let content_bounds = canvas_outer.shrink(14.0);
    let aspect = if let Some(tex) = source_tex {
        let sz = tex.size_vec2();
        if sz.y > 0.0 { sz.x / sz.y } else { 1.0 }
    } else if state.width > 0 && state.height > 0 {
        state.width as f32 / state.height as f32
    } else {
        1.0
    };
    let image_rect = fit_aspect_rect(content_bounds, aspect);

    // 底图区域微暗棋盘格底纹（便于区分边缘与透明像素）
    paint_checkerboard(painter, image_rect);

    // 底图渲染
    let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    if let Some(tex) = source_tex {
        painter.image(tex.id(), image_rect, uv_full, Color32::WHITE);
    } else {
        painter.rect_filled(
            image_rect,
            CornerRadius::same(8),
            Color32::from_rgba_unmultiplied(18, 20, 44, 150),
        );
        painter.text(
            image_rect.center(),
            egui::Align2::CENTER_CENTER,
            "未加载底图预览，仍可直接绘制局部蒙版",
            egui::FontId::proportional(14.0),
            FAINT,
        );
    }

    // 处理左键拖动/点按连续涂抹
    let primary_down = ctx.input(|i| i.pointer.primary_down());
    let interact_pos = response
        .interact_pointer_pos()
        .or_else(|| ctx.input(|i| i.pointer.interact_pos()));

    let ref_edge = image_rect.width().max(image_rect.height()).max(1.0);
    let radius_norm = state.brush_radius_px / ref_edge;

    let to_uv = |pos: Pos2| -> (f32, f32) {
        (
            (pos.x - image_rect.left()) / image_rect.width().max(1.0),
            (pos.y - image_rect.top()) / image_rect.height().max(1.0),
        )
    };

    let active_painting =
        (response.is_pointer_button_down_on() && primary_down)
            || response.dragged_by(egui::PointerButton::Primary);

    if active_painting {
        if !state.stroke_active {
            state.begin_stroke();
        }
        if let Some(pos) = interact_pos {
            let uv = to_uv(pos);
            let prev = state.last_paint_uv.unwrap_or(uv);
            state.paint_segment(prev.0, prev.1, uv.0, uv.1, radius_norm, state.erase_mode);
            state.last_paint_uv = Some(uv);
        }
    } else if response.clicked_by(egui::PointerButton::Primary) {
        if let Some(pos) = interact_pos {
            let uv = to_uv(pos);
            state.begin_stroke();
            state.paint_segment(uv.0, uv.1, uv.0, uv.1, radius_norm, state.erase_mode);
            state.end_stroke();
        }
    } else if !primary_down && (state.stroke_active || state.last_paint_uv.is_some()) {
        state.end_stroke();
    }

    // 实时叠加发光薰衣草紫蒙版纹理（仅在 dirty 时重建，60fps 零卡顿）
    if let Some(overlay) = state.ensure_overlay_texture(ctx) {
        painter.image(overlay.id(), image_rect, uv_full, Color32::WHITE);
    }

    // 底图精细珠光边框
    painter.rect_stroke(
        image_rect,
        CornerRadius::same(2),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(230, 224, 255, 96)),
        StrokeKind::Outside,
    );

    // 跟随鼠标的发光圆形笔刷光标圈
    if let Some(pointer_pos) = response.hover_pos().or(if active_painting { interact_pos } else { None }) {
        if canvas_outer.contains(pointer_pos) {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            let clipped = painter.with_clip_rect(canvas_outer.shrink(1.0));
            paint_brush_cursor(&clipped, pointer_pos, state.brush_radius_px, state.erase_mode);
        }
    }
}

fn draw_footer(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut InpaintMaskState,
    footer_rect: Rect,
) -> Option<InpaintMaskAction> {
    let mut result = None;
    let painted_ratio = state.painted_ratio();
    let can_apply = painted_ratio > MIN_APPLY_RATIO;

    ui.scope_builder(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // 左侧状态与快捷键提示
            if let Some(err) = &state.last_error {
                ui.label(egui::RichText::new(err).size(13.0).color(ERR_TEXT));
            } else {
                let mode_hint = if state.invert_output {
                    "当前导出：白底遮罩 PNG"
                } else {
                    "当前导出：OpenAI 透明洞蒙版 PNG"
                };
                ui.label(
                    egui::RichText::new(format!(
                        "左键连续涂抹 · [ / ] 缩放笔刷 · Ctrl+Z 撤回 · Esc 关闭 · {mode_hint}"
                    ))
                    .size(12.5)
                    .color(FAINT),
                );
            }

            // 右侧操作按钮
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let apply_resp = draw_luminous_primary_button(
                    ctx,
                    ui,
                    "应用蒙版并进入局部编辑",
                    can_apply,
                    Vec2::new(224.0, 38.0),
                );
                let apply_resp = if can_apply {
                    apply_resp.on_hover_text("导出当前局部蒙版并进入重绘编辑流程")
                } else {
                    apply_resp.on_hover_text("请先在画布上涂抹需要 AI 修改的局部区域")
                };

                if can_apply && apply_resp.clicked() {
                    match state.encode_mask_png() {
                        Ok(mask_png_bytes) => {
                            result = Some(InpaintMaskAction::ApplyMask {
                                source_path: state.source_path.clone(),
                                mask_png_bytes,
                                painted_ratio,
                            });
                        }
                        Err(err) => {
                            state.last_error = Some(err);
                        }
                    }
                }

                ui.add_space(10.0);

                if draw_glass_action_button(ui, "取消", true, Vec2::new(88.0, 38.0)).clicked() {
                    result = Some(InpaintMaskAction::Close);
                }
            });
        });
    });

    result
}

// ───────────────────────── 视觉原语绘制辅助 ─────────────────────────

fn paint_modal_glass_shell(painter: &egui::Painter, rect: Rect) {
    let radius = CornerRadius::same(RADIUS_MODAL);

    // 三层深靛弥散外投影
    for (spread, alpha) in [(2.0_f32, 82u8), (8.0_f32, 46u8), (18.0_f32, 24u8)] {
        painter.rect_filled(
            rect.expand(spread),
            CornerRadius::same(RADIUS_MODAL.saturating_add(spread.min(18.0) as u8)),
            Color32::from_rgba_unmultiplied(6, 6, 24, alpha),
        );
    }

    // 深邃琉璃主底色
    painter.rect_filled(rect, radius, GLASS_PANEL);

    // 顶侧柔和月光漫反射渐变层
    let sheen_h = (rect.height() * 0.22).min(160.0);
    let sheen_rect = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + sheen_h));
    let mut sheen = egui::Mesh::default();
    let top_col = Color32::from_rgba_unmultiplied(210, 206, 255, 20);
    let bot_col = Color32::from_rgba_unmultiplied(210, 206, 255, 0);
    sheen.colored_vertex(sheen_rect.left_top(), top_col);
    sheen.colored_vertex(sheen_rect.right_top(), top_col);
    sheen.colored_vertex(sheen_rect.right_bottom(), bot_col);
    sheen.colored_vertex(sheen_rect.left_bottom(), bot_col);
    sheen.add_triangle(0, 1, 2);
    sheen.add_triangle(0, 2, 3);
    painter.with_clip_rect(rect.shrink(1.0)).add(egui::Shape::mesh(sheen));

    // 珠光玻璃外框与顶部高光
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(228, 224, 255, 92)),
        StrokeKind::Inside,
    );
    let r = RADIUS_MODAL as f32;
    if rect.width() > r * 2.0 + 2.0 {
        painter.line_segment(
            [
                Pos2::new(rect.left() + r, rect.top() + 1.0),
                Pos2::new(rect.right() - r, rect.top() + 1.0),
            ],
            Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 86)),
        );
        painter.line_segment(
            [
                Pos2::new(rect.left() + r, rect.bottom() - 1.0),
                Pos2::new(rect.right() - r, rect.bottom() - 1.0),
            ],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 88)),
        );
    }
}

fn draw_status_badge(ui: &mut egui::Ui, text: &str, active: bool) {
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::proportional(12.5),
        if active { INK } else { FAINT },
    );
    let desired = Vec2::new(galley.size().x + 24.0, 26.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same(13);

    let (fill, border, dot_col) = if active {
        (
            Color32::from_rgba_unmultiplied(128, 114, 240, 82),
            Color32::from_rgba_unmultiplied(214, 200, 255, 148),
            LAVENDER,
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(30, 30, 62, 130),
            Color32::from_rgba_unmultiplied(186, 182, 224, 68),
            FAINT,
        )
    };

    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, border), StrokeKind::Inside);

    let dot_center = Pos2::new(rect.left() + 10.5, rect.center().y);
    painter.circle_filled(dot_center, 3.2, dot_col);
    painter.galley(
        Pos2::new(rect.left() + 18.0, rect.center().y - galley.size().y * 0.5),
        galley,
        if active { INK } else { FAINT },
    );
}

fn draw_close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    let radius = CornerRadius::same(10);

    let fill = if hovered {
        Color32::from_rgba_unmultiplied(255, 132, 160, 72)
    } else {
        GLASS_BTN
    };
    let border = if hovered {
        Color32::from_rgba_unmultiplied(255, 184, 202, 175)
    } else {
        EDGE_SOFT
    };
    let cross_col = if hovered { INK } else { DIM };

    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, border), StrokeKind::Inside);

    let c = rect.center();
    let d = 5.2_f32;
    painter.line_segment(
        [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
        Stroke::new(1.6_f32, cross_col),
    );
    painter.line_segment(
        [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
        Stroke::new(1.6_f32, cross_col),
    );

    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.on_hover_text("关闭蒙版编辑器（Esc）")
}

fn draw_pill_button(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    accent: Color32,
    min_size: Vec2,
) -> egui::Response {
    let text_col = if selected { INK } else { DIM };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), text_col);
    let desired = Vec2::new(
        min_size.x.max(galley.size().x + 22.0),
        min_size.y.max(galley.size().y + 10.0),
    );
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_PILL);

    let fill = if selected {
        Color32::from_rgba_unmultiplied(
            accent.r(),
            accent.g(),
            accent.b(),
            if hovered { 132 } else { 104 },
        )
    } else if hovered {
        GLASS_BTN_HOVER
    } else {
        GLASS_BTN
    };
    let border = if selected {
        Color32::from_rgba_unmultiplied(240, 234, 255, 192)
    } else if hovered {
        EDGE_BRIGHT
    } else {
        EDGE_SOFT
    };

    painter.rect_filled(rect, radius, fill);
    if selected && rect.width() > 26.0 {
        painter.line_segment(
            [
                Pos2::new(rect.left() + RADIUS_PILL as f32, rect.top() + 1.0),
                Pos2::new(rect.right() - RADIUS_PILL as f32, rect.top() + 1.0),
            ],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 120)),
        );
    }
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, border), StrokeKind::Inside);
    painter.galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_col,
    );

    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn draw_glass_action_button(
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    min_size: Vec2,
) -> egui::Response {
    let text_col = if enabled { INK } else { FAINT };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), text_col);
    let desired = Vec2::new(
        min_size.x.max(galley.size().x + 22.0),
        min_size.y.max(galley.size().y + 10.0),
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    let hovered = enabled && response.hovered();
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_PILL);

    let fill = if !enabled {
        Color32::from_rgba_unmultiplied(26, 26, 54, 96)
    } else if hovered {
        GLASS_BTN_HOVER
    } else {
        GLASS_BTN
    };
    let border = if !enabled {
        Color32::from_rgba_unmultiplied(150, 148, 192, 42)
    } else if hovered {
        EDGE_BRIGHT
    } else {
        EDGE_SOFT
    };

    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, border), StrokeKind::Inside);
    painter.galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        text_col,
    );

    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn draw_luminous_primary_button(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    size: Vec2,
) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let painter = ui.painter();
    let radius = CornerRadius::same(12);

    if enabled {
        // 外环柔和发光晕
        painter.rect_filled(
            rect.expand(if hovered { 3.5 } else { 2.0 }),
            CornerRadius::same(15),
            Color32::from_rgba_unmultiplied(154, 140, 255, if hovered { 64 } else { 36 }),
        );

        let lift: i16 = if pressed {
            -10
        } else if hovered {
            18
        } else {
            0
        };
        let shift = |c: Color32| {
            Color32::from_rgb(
                (c.r() as i16 + lift).clamp(0, 255) as u8,
                (c.g() as i16 + lift).clamp(0, 255) as u8,
                (c.b() as i16 + lift).clamp(0, 255) as u8,
            )
        };
        let left_col = shift(ACCENT);
        let right_col = shift(VIOLET);

        // 平滑水平渐变填充
        painter.rect_filled(rect, radius, lerp_color(left_col, right_col, 0.5));
        if let Some(mesh) = build_horizontal_gradient_mesh(rect.shrink(0.5), 11.5, left_col, right_col) {
            painter.add(egui::Shape::mesh(mesh));
        }

        // 流光扫掠亮带（悬停时轻柔流动）
        let time = ctx.input(|i| i.time);
        if hovered {
            let phase = ((time * 0.75) % 1.0) as f32;
            let sheen_x = rect.left() + rect.width() * (phase * 1.4 - 0.2);
            let sheen_w = rect.width() * 0.24;
            let clip = painter.with_clip_rect(rect.shrink(1.0));
            let mut band = egui::Mesh::default();
            let c_clear = Color32::from_rgba_unmultiplied(255, 255, 255, 0);
            let c_mid = Color32::from_rgba_unmultiplied(255, 252, 255, 62);
            let skew = 16.0_f32;
            band.colored_vertex(Pos2::new(sheen_x - sheen_w, rect.top()), c_clear);
            band.colored_vertex(Pos2::new(sheen_x, rect.top()), c_mid);
            band.colored_vertex(Pos2::new(sheen_x + sheen_w, rect.top()), c_clear);
            band.colored_vertex(Pos2::new(sheen_x - sheen_w - skew, rect.bottom()), c_clear);
            band.colored_vertex(Pos2::new(sheen_x - skew, rect.bottom()), c_mid);
            band.colored_vertex(Pos2::new(sheen_x + sheen_w - skew, rect.bottom()), c_clear);
            band.add_triangle(0, 1, 4);
            band.add_triangle(0, 4, 3);
            band.add_triangle(1, 2, 5);
            band.add_triangle(1, 5, 4);
            clip.add(egui::Shape::mesh(band));
            ctx.request_repaint();
        }

        // 顶部高光丝线与珠光描边
        if rect.width() > 28.0 {
            painter.line_segment(
                [
                    Pos2::new(rect.left() + 12.0, rect.top() + 1.0),
                    Pos2::new(rect.right() - 12.0, rect.top() + 1.0),
                ],
                Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(255, 255, 255, if hovered { 172 } else { 128 }),
                ),
            );
        }
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(244, 240, 255, if hovered { 210 } else { 154 }),
            ),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(36, 36, 74, 150));
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, EDGE_SOFT), StrokeKind::Inside);
    }

    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(14.0),
        if enabled { Color32::WHITE } else { FAINT },
    );

    if hovered {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn draw_toolbar_divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(6.0, 22.0), egui::Sense::hover());
    ui.painter().line_segment(
        [rect.center_top(), rect.center_bottom()],
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(216, 212, 255, 42)),
    );
}

fn paint_brush_cursor(painter: &egui::Painter, center: Pos2, radius: f32, erase_mode: bool) {
    let r = radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
    if erase_mode {
        // 橡皮擦光标：暖琥珀柔和外晕 + 双层明暗高对比圆环 + 中心微叉
        painter.circle_stroke(
            center,
            r + 2.0,
            Stroke::new(3.0_f32, Color32::from_rgba_unmultiplied(240, 186, 140, 56)),
        );
        painter.circle_stroke(
            center,
            (r - 1.0).max(1.0),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(12, 12, 28, 175)),
        );
        painter.circle_stroke(
            center,
            r,
            Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(255, 222, 188, 240)),
        );
        let d = 3.5_f32;
        painter.line_segment(
            [Pos2::new(center.x - d, center.y - d), Pos2::new(center.x + d, center.y + d)],
            Stroke::new(1.3_f32, Color32::from_rgba_unmultiplied(255, 226, 196, 230)),
        );
        painter.line_segment(
            [Pos2::new(center.x + d, center.y - d), Pos2::new(center.x - d, center.y + d)],
            Stroke::new(1.3_f32, Color32::from_rgba_unmultiplied(255, 226, 196, 230)),
        );
    } else {
        // 画笔光标：发光薰衣草光晕 + 暗衬线 + 珠光紫主环 + 中心亮点
        painter.circle_filled(
            center,
            r,
            Color32::from_rgba_unmultiplied(178, 146, 255, 34),
        );
        painter.circle_stroke(
            center,
            r + 2.2,
            Stroke::new(3.2_f32, Color32::from_rgba_unmultiplied(172, 142, 255, 72)),
        );
        painter.circle_stroke(
            center,
            (r - 1.0).max(1.0),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(12, 12, 28, 175)),
        );
        painter.circle_stroke(
            center,
            r,
            Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(238, 226, 255, 245)),
        );
        painter.circle_filled(center, 2.0, Color32::from_rgba_unmultiplied(244, 238, 255, 235));
    }
}

fn paint_checkerboard(painter: &egui::Painter, rect: Rect) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let cell = (rect.width().max(rect.height()) / 32.0).clamp(14.0, 28.0);
    let cols = (rect.width() / cell).ceil() as usize;
    let rows = (rect.height() / cell).ceil() as usize;
    let c_dark = Color32::from_rgb(20, 22, 46);
    let c_light = Color32::from_rgb(28, 30, 58);

    let mut mesh = egui::Mesh::default();
    for r in 0..rows {
        let y0 = rect.top() + r as f32 * cell;
        let y1 = (y0 + cell).min(rect.bottom());
        for c in 0..cols {
            let x0 = rect.left() + c as f32 * cell;
            let x1 = (x0 + cell).min(rect.right());
            let col = if (r + c) % 2 == 0 { c_dark } else { c_light };
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(Pos2::new(x0, y0), col);
            mesh.colored_vertex(Pos2::new(x1, y0), col);
            mesh.colored_vertex(Pos2::new(x1, y1), col);
            mesh.colored_vertex(Pos2::new(x0, y1), col);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn paint_sparkle(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    let r = radius.max(1.0);
    let w = r * 0.28;
    painter.circle_filled(
        center,
        r * 1.15,
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 38),
    );
    let pts = [
        Pos2::new(center.x, center.y - r),
        Pos2::new(center.x + w, center.y - w),
        Pos2::new(center.x + r, center.y),
        Pos2::new(center.x + w, center.y + w),
        Pos2::new(center.x, center.y + r),
        Pos2::new(center.x - w, center.y + w),
        Pos2::new(center.x - r, center.y),
        Pos2::new(center.x - w, center.y - w),
    ];
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, Color32::WHITE);
    for p in pts {
        mesh.colored_vertex(p, color);
    }
    for i in 0..8u32 {
        mesh.add_triangle(0, 1 + i, 1 + ((i + 1) % 8));
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn build_horizontal_gradient_mesh(
    rect: Rect,
    radius: f32,
    left_col: Color32,
    right_col: Color32,
) -> Option<egui::Mesh> {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return None;
    }
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let per_corner = 8usize;
    let mut ring: Vec<Pos2> = Vec::with_capacity(4 * (per_corner + 1));
    let corners = [
        (Pos2::new(rect.left() + r, rect.top() + r), std::f32::consts::PI),
        (Pos2::new(rect.right() - r, rect.top() + r), std::f32::consts::PI * 1.5),
        (Pos2::new(rect.right() - r, rect.bottom() - r), 0.0),
        (Pos2::new(rect.left() + r, rect.bottom() - r), std::f32::consts::PI * 0.5),
    ];
    for (center, start) in corners {
        for step in 0..=per_corner {
            let angle = start + std::f32::consts::FRAC_PI_2 * (step as f32 / per_corner as f32);
            let p = center + Vec2::new(angle.cos(), angle.sin()) * r;
            if ring.last().is_none_or(|last| (*last - p).length_sq() > 1e-5) {
                ring.push(p);
            }
        }
    }
    if ring.len() < 3 {
        return None;
    }

    let w = rect.width().max(1.0);
    let color_at = |x: f32| {
        let t = ((x - rect.left()) / w).clamp(0.0, 1.0);
        lerp_color(left_col, right_col, t)
    };

    let mut mesh = egui::Mesh::default();
    let center = rect.center();
    mesh.colored_vertex(center, color_at(center.x));
    for &p in &ring {
        mesh.colored_vertex(p, color_at(p.x));
    }
    let n = ring.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + ((i + 1) % n));
    }
    Some(mesh)
}

fn fit_aspect_rect(bounds: Rect, aspect: f32) -> Rect {
    let safe_aspect = if aspect.is_finite() && aspect > 1e-4 {
        aspect
    } else {
        1.0
    };
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    let bounds_aspect = bw / bh;
    let size = if safe_aspect > bounds_aspect {
        Vec2::new(bw, (bw / safe_aspect).max(1.0))
    } else {
        Vec2::new((bh * safe_aspect).max(1.0), bh)
    };
    Rect::from_center_size(bounds.center(), size)
}

fn brush_step(current: f32) -> f32 {
    if current < 24.0 {
        4.0
    } else if current < 64.0 {
        6.0
    } else {
        10.0
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

// ───────────────────────── 单元测试 ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_open_for_image_caps_resolution_and_preserves_aspect() {
        let mut state = InpaintMaskState::default();
        state.open_for_image(
            "月下青灯".to_owned(),
            Some(PathBuf::from("demo.png")),
            2560,
            1280,
        );
        assert!(state.open);
        assert_eq!(state.width, 1024);
        assert_eq!(state.height, 512);
        assert_eq!(state.mask_bytes().len(), 1024 * 512);
        assert_eq!(state.painted_ratio(), 0.0);

        // 竖图也按长边 1024 等比约束
        state.open_for_image("立绘".to_owned(), None, 1500, 3000);
        assert_eq!(state.width, 512);
        assert_eq!(state.height, 1024);

        // 小于 1024 时保持原分辨率
        state.open_for_image("小图".to_owned(), None, 640, 480);
        assert_eq!(state.width, 640);
        assert_eq!(state.height, 480);

        // 零尺寸安全兜底
        state.open_for_image("空图".to_owned(), None, 0, 0);
        assert_eq!(state.width, 512);
        assert_eq!(state.height, 512);
    }

    #[test]
    fn test_continuous_segment_stroke_has_no_gaps() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("连线测试".to_owned(), None, 200, 200);

        // 从左上到右下一次性拉出大跨度斜线，验证插值/胶囊算法绝不断点
        state.paint_segment(0.10, 0.15, 0.90, 0.85, 0.04, false);
        assert!(state.painted_ratio() > 0.01);

        // 沿线段密集采样 256 个点，确认每一处中心像素均被完整涂抹为 255
        for step in 0..=256 {
            let t = step as f32 / 256.0;
            let u = 0.10 + (0.90 - 0.10) * t;
            let v = 0.15 + (0.85 - 0.15) * t;
            let px = ((u * state.width as f32).floor() as usize).min(state.width - 1);
            let py = ((v * state.height as f32).floor() as usize).min(state.height - 1);
            let val = state.mask_bytes()[py * state.width + px];
            assert_eq!(
                val, 255,
                "连续画线在采样点 ({px}, {py}) 出现断点"
            );
        }

        // 远离线段的角落像素必须保持未涂抹（0）
        assert_eq!(state.mask_bytes()[0], 0);
        assert_eq!(state.mask_bytes()[state.width - 1], 0);
    }

    #[test]
    fn test_eraser_clears_painted_region() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("橡皮擦测试".to_owned(), None, 128, 128);

        // 先在中心涂出大圆
        state.paint_segment(0.5, 0.5, 0.5, 0.5, 0.25, false);
        let ratio_after_paint = state.painted_ratio();
        assert!(ratio_after_paint > 0.12);
        let center_idx = 64 * state.width + 64;
        assert_eq!(state.mask_bytes()[center_idx], 255);

        // 用较小橡皮擦挖空中心
        state.paint_segment(0.5, 0.5, 0.5, 0.5, 0.10, true);
        let ratio_after_erase = state.painted_ratio();
        assert!(ratio_after_erase < ratio_after_paint);
        assert!(ratio_after_erase > 0.0);
        assert_eq!(state.mask_bytes()[center_idx], 0);

        // 环形外圈某点仍保持 255
        let ring_idx = 64 * state.width + (64 + 22);
        assert_eq!(state.mask_bytes()[ring_idx], 255);

        // 大半径橡皮擦彻底擦干净
        state.paint_segment(0.5, 0.5, 0.5, 0.5, 0.35, true);
        assert_eq!(state.painted_ratio(), 0.0);
    }

    #[test]
    fn test_invert_mask_and_twelve_step_undo() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("撤回与反选".to_owned(), None, 128, 128);

        // 连续落 15 笔互不重叠的小点，撤回栈上限应严格截断为 12 步
        for i in 0..15 {
            let u = 0.08 + (i % 5) as f32 * 0.20;
            let v = 0.15 + (i / 5) as f32 * 0.30;
            state.begin_stroke();
            state.paint_segment(u, v, u, v, 0.04, false);
            state.end_stroke();
        }
        assert_eq!(state.undo_depth(), MAX_UNDO_STEPS);

        let ratio_before_invert = state.painted_ratio();
        let snapshot_before_invert = state.mask_bytes().to_vec();
        assert!(ratio_before_invert > 0.01 && ratio_before_invert < 0.5);

        // 执行反选：涂抹占比应严格互补
        state.invert_mask();
        let ratio_after_invert = state.painted_ratio();
        assert!((ratio_before_invert + ratio_after_invert - 1.0).abs() < 1e-5);
        assert_eq!(state.undo_depth(), MAX_UNDO_STEPS);

        // 第一步撤回恢复到反选前状态
        assert!(state.undo_stroke());
        assert_eq!(state.mask_bytes(), snapshot_before_invert.as_slice());

        // 剩余还可再撤回 11 步（总计 12 步），第 13 次撤回返回 false
        let mut extra_undos = 0usize;
        while state.undo_stroke() {
            extra_undos += 1;
        }
        assert_eq!(extra_undos, MAX_UNDO_STEPS - 1);
        assert!(!state.undo_stroke());
        // 因最初 15 笔 + 1 次反选共 16 次操作，12 步栈淘汰了最早 4 笔，撤回到底后仍留存最早几笔
        assert!(state.painted_ratio() > 0.0);
    }

    #[test]
    fn test_encode_mask_png_openai_transparent_hole_mode() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("透明洞导出".to_owned(), Some(PathBuf::from("a.png")), 64, 64);
        state.invert_output = false;

        // 中心涂抹一块区域
        state.paint_segment(0.5, 0.5, 0.5, 0.5, 0.20, false);

        let png_bytes = state.encode_mask_png().expect("标准 OpenAI 蒙版 PNG 编码应成功");
        let decoded = image::load_from_memory_with_format(&png_bytes, ImageFormat::Png)
            .expect("导出的 PNG 字节应可正确解码")
            .to_rgba8();

        assert_eq!(decoded.dimensions(), (64, 64));
        // 涂抹区：alpha = 0（透明洞供 AI 重绘）
        assert_eq!(*decoded.get_pixel(32, 32), Rgba([0, 0, 0, 0]));
        // 保留区：alpha = 255（不透明保留原图）
        assert_eq!(*decoded.get_pixel(0, 0), Rgba([0, 0, 0, 255]));
        assert_eq!(*decoded.get_pixel(63, 63), Rgba([0, 0, 0, 255]));
    }

    #[test]
    fn test_encode_mask_png_white_matte_mode() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("白底遮罩导出".to_owned(), None, 64, 48);
        state.invert_output = true;

        // 涂抹中心区域
        state.paint_segment(0.5, 0.5, 0.5, 0.5, 0.22, false);

        let png_bytes = state.encode_mask_png().expect("白底遮罩 PNG 编码应成功");
        let decoded = image::load_from_memory_with_format(&png_bytes, ImageFormat::Png)
            .expect("白底遮罩 PNG 应可正确解码")
            .to_rgba8();

        assert_eq!(decoded.dimensions(), (64, 48));
        // 涂抹区：纯白 (255, 255, 255, 255)
        assert_eq!(*decoded.get_pixel(32, 24), Rgba([255, 255, 255, 255]));
        // 保留区：纯黑 (0, 0, 0, 255)
        assert_eq!(*decoded.get_pixel(0, 0), Rgba([0, 0, 0, 255]));
        assert_eq!(*decoded.get_pixel(63, 47), Rgba([0, 0, 0, 255]));
    }

    #[test]
    fn test_grouped_stroke_and_clear_mask_undo() {
        let mut state = InpaintMaskState::default();
        state.open_for_image("合并笔触与清空".to_owned(), None, 100, 100);

        // 单笔包含多次连续段拖动，应只占 1 步撤回
        state.begin_stroke();
        state.paint_segment(0.2, 0.2, 0.5, 0.2, 0.05, false);
        state.paint_segment(0.5, 0.2, 0.8, 0.5, 0.05, false);
        state.end_stroke();
        assert_eq!(state.undo_depth(), 1);
        let ratio = state.painted_ratio();
        assert!(ratio > 0.02);

        // 清空蒙版后可一步撤回完整恢复
        state.clear_mask();
        assert_eq!(state.painted_ratio(), 0.0);
        assert_eq!(state.undo_depth(), 2);

        assert!(state.undo_stroke());
        assert!((state.painted_ratio() - ratio).abs() < 1e-6);

        // 再撤回一步恢复空白画布
        assert!(state.undo_stroke());
        assert_eq!(state.painted_ratio(), 0.0);
    }
}
