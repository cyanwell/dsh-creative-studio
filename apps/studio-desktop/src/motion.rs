//! 纯 Rust 原生 60fps 物理动效内核与 GPU 实时视频转场合成器。
//!
//! 只依赖 `eframe::egui` 与 `std`，零外部 crate、零 FFmpeg 预览开销：
//! - [`Spring1D`]：半隐式辛欧拉二阶物理弹簧（内置 `<= 1/120s` 子步防爆炸与收敛吸附）。
//! - [`NavRailSpring`]：左侧导览栏月光玻璃胶囊平滑滑行器（带速度感应星辉尾迹）。
//! - [`PageTransition`]：主内容区 200ms 电影叠化薄幕与微幅位移过渡状态机。
//! - [`ken_burns_uv`]：纯 GPU 60fps 静态图运镜（推近 / 拉远 / 左摇 / 右摇）UV 计算器。
//! - [`paint_gpu_transition`]：8 种 GPU 实时视频转场合成器（与 FFmpeg `xfade` 视觉一致）。

use std::f32::consts::{PI, TAU};

use eframe::egui::{
    self, Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId,
    epaint::Vertex, pos2, vec2,
};

/// 弹簧数值积分允许的最大单次子步长（120Hz）。
const MAX_SPRING_SUBSTEP: f32 = 1.0 / 120.0;
/// 位置收敛阈值。
const SPRING_POS_EPS: f32 = 0.001;
/// 速度收敛阈值。
const SPRING_VEL_EPS: f32 = 0.005;

// ───────────────────────────── 基础缓动数学原语 ─────────────────────────────

/// 三次快启缓收曲线（`0..=1 -> 0..=1`）。
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = sanitize_unit(t);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

/// 三次起止对称缓动曲线（`0..=1 -> 0..=1`）。
#[inline]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = sanitize_unit(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

/// 五次 Ken Perlin 平滑起止 S 曲线：在端点处一阶与二阶导数均为 0，最适合电影运镜。
#[inline]
pub fn smootherstep(t: f32) -> f32 {
    let t = sanitize_unit(t);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// 帧率无关指数阻尼系数：`1 - exp(-lambda * dt)`。
#[inline]
pub fn damp_factor(lambda: f32, dt: f32) -> f32 {
    if !dt.is_finite() || dt <= 0.0 || !lambda.is_finite() || lambda <= 0.0 {
        return 0.0;
    }
    1.0 - (-lambda * dt.clamp(0.0, 0.1)).exp()
}

#[inline]
fn sanitize_unit(t: f32) -> f32 {
    if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 }
}

// ───────────────────────────── 1. 真实二阶物理弹簧 ─────────────────────────────

/// 真实一维二阶物理弹簧（单位质量 `m = 1`）：
/// `a = stiffness * (target - value) - damping * velocity`。
///
/// 采用半隐式辛欧拉（Semi-Implicit Euler）积分，并在内部把较大 `dt` 拆分为
/// `<= 1/120s` 的子步，确保在 30Hz / 60Hz / 144Hz 或窗口切回大间隔下都不会数值发散。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring1D {
    pub value: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring1D {
    /// 构造自定义刚度与阻尼的弹簧。
    pub const fn new(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self { value: initial, velocity: 0.0, stiffness, damping }
    }

    /// 高响应轻弹性预设（`ζ ≈ 0.74`，~280ms 利落落位并带约 3% 温润微弹），
    /// 适合导航胶囊、页签指示条与轻快切换。
    pub const fn snappy(initial: f32) -> Self {
        Self { value: initial, velocity: 0.0, stiffness: 360.0, damping: 28.0 }
    }

    /// 柔和无过冲预设（`ζ ≈ 1.04`，单调平滑贴合），
    /// 适合抽屉展开、透明度过渡与光影缓变。
    pub const fn gentle(initial: f32) -> Self {
        Self { value: initial, velocity: 0.0, stiffness: 180.0, damping: 28.0 }
    }

    /// 立即落位到指定值并清零速度（常用于首次布局初始化）。
    pub fn snap_to(&mut self, value: f32) {
        self.value = if value.is_finite() { value } else { 0.0 };
        self.velocity = 0.0;
    }

    /// 判断当前弹簧是否已经收敛到 `target`。
    #[inline]
    pub fn is_settled(&self, target: f32) -> bool {
        (self.value - target).abs() < SPRING_POS_EPS && self.velocity.abs() < SPRING_VEL_EPS
    }

    /// 推进一个时间步 `dt`（秒），返回弹簧是否仍在运动。
    ///
    /// - 内部自动将大 `dt` 拆分为 `<= 1/120s` 的子步，防止高刚度数值爆炸；
    /// - 满足 `|value - target| < 0.001 && |velocity| < 0.005` 时自动归位至 `target`
    ///   并清零速度，返回 `false` 以便上层停止 `request_repaint()`。
    pub fn step(&mut self, target: f32, dt: f32) -> bool {
        if !target.is_finite() {
            return false;
        }
        if !self.value.is_finite() || !self.velocity.is_finite() {
            self.snap_to(target);
            return false;
        }
        if !dt.is_finite() || dt <= 0.0 {
            if self.is_settled(target) {
                self.value = target;
                self.velocity = 0.0;
                return false;
            }
            return true;
        }

        // 将极端帧间隔封顶到 1 秒并按 <= 1/120s 拆分子步，兼顾大步长单测与防卡死
        let total_dt = dt.min(1.0);
        let substeps = ((total_dt / MAX_SPRING_SUBSTEP).ceil() as u32).max(1);
        let sub_dt = total_dt / substeps as f32;
        let k = self.stiffness.max(0.0);
        let c = self.damping.max(0.0);

        for _ in 0..substeps {
            let accel = (target - self.value) * k - self.velocity * c;
            self.velocity += accel * sub_dt;
            self.value += self.velocity * sub_dt;
        }

        if !self.value.is_finite() || !self.velocity.is_finite() || self.is_settled(target) {
            self.value = target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

// ───────────────────────────── 2. 导览栏滑行玻璃胶囊 ─────────────────────────────

/// 侧边导览栏选中高亮月光玻璃胶囊的物理滑行器。
///
/// 使用两根独立的 [`Spring1D::snappy`] 分别驱动目标矩形的 `y` 与 `height`：
/// - 首次绘制直接贴合目标，避免冷启动首帧从顶部坠落；
/// - 切换页签时沿导览栏丝滑滑行，并根据瞬时滑行速度拖出柔和的薰衣草星辉尾迹光晕；
/// - 运动期间自动调用 `ctx.request_repaint()`，静止后自动停帧省电。
#[derive(Clone, Copy, Debug)]
pub struct NavRailSpring {
    y: Spring1D,
    height: Spring1D,
    initialized: bool,
}

impl Default for NavRailSpring {
    fn default() -> Self {
        Self::new()
    }
}

impl NavRailSpring {
    pub const fn new() -> Self {
        Self {
            y: Spring1D::snappy(0.0),
            height: Spring1D::snappy(40.0),
            initialized: false,
        }
    }

    /// 重置初始化状态，下一次绘制将直接贴合目标项矩形。
    pub fn reset(&mut self) {
        self.initialized = false;
        self.y.velocity = 0.0;
        self.height.velocity = 0.0;
    }

    /// 返回当前胶囊插值矩形（未初始化时直接返回 `target_rect`）。
    pub fn current_rect(&self, target_rect: Rect) -> Rect {
        if !self.initialized {
            return target_rect;
        }
        let h = self.height.value.max(4.0);
        Rect::from_min_max(
            pos2(target_rect.left(), self.y.value),
            pos2(target_rect.right(), self.y.value + h),
        )
    }

    /// 检查胶囊相对 `target_rect` 是否仍在滑行中。
    pub fn is_moving(&self, target_rect: Rect) -> bool {
        self.initialized
            && (!self.y.is_settled(target_rect.top())
                || !self.height.is_settled(target_rect.height()))
    }

    /// 推进弹簧并绘制月光发光玻璃滑行胶囊、左侧竖条指示器与速度尾迹光晕。
    ///
    /// 建议在遍历绘制导航文字与图标**之前**调用（先算出选中项的 `target_rect`，
    /// 或用背景层 painter 绘制），使文字与图标清晰浮在胶囊上方。
    /// 返回当前帧胶囊实际绘制的屏幕矩形。
    pub fn paint_rail_capsule(
        &mut self,
        painter: &Painter,
        target_rect: Rect,
        dt: f32,
        ctx: &egui::Context,
    ) -> Rect {
        if !self.initialized {
            self.y.snap_to(target_rect.top());
            self.height.snap_to(target_rect.height());
            self.initialized = true;
        } else {
            let safe_dt = if dt.is_finite() { dt.clamp(0.0, 0.08) } else { 1.0 / 60.0 };
            let moving_y = self.y.step(target_rect.top(), safe_dt);
            let moving_h = self.height.step(target_rect.height(), safe_dt);
            if moving_y || moving_h {
                ctx.request_repaint();
            }
        }

        let capsule = self.current_rect(target_rect);
        let radius = CornerRadius::same(12);
        let vel = self.y.velocity;
        let speed_norm = (vel.abs() / 900.0).clamp(0.0, 1.0);

        // 1. 滑行尾迹星辉光晕（沿速度反方向柔和拖尾，顶点渐变零硬边）
        if speed_norm > 0.02 {
            let trail_len = (vel.abs() * 0.036).min(capsule.height() * 1.25);
            let trail_alpha = (44.0 * speed_norm).round().clamp(0.0, 64.0) as u8;
            let near_col = Color32::from_rgba_unmultiplied(166, 154, 250, trail_alpha);
            let far_col = Color32::from_rgba_unmultiplied(142, 166, 255, 0);
            let (top_y, bot_y, top_col, bot_col) = if vel > 0.0 {
                // 向下滑行：尾迹在上方
                (capsule.top() - trail_len, capsule.top() + 8.0, far_col, near_col)
            } else {
                // 向上滑行：尾迹在下方
                (capsule.bottom() - 8.0, capsule.bottom() + trail_len, near_col, far_col)
            };
            let trail_rect = Rect::from_min_max(
                pos2(capsule.left() + 4.0, top_y),
                pos2(capsule.right() - 4.0, bot_y),
            );
            paint_vertical_gradient(painter, trail_rect, top_col, bot_col);
        }

        // 2. 柔和外月晕（运动时轻微提亮，营造流光浮动感）
        let halo_alpha = (20.0 + 18.0 * speed_norm).round() as u8;
        painter.rect_filled(
            capsule.expand(2.5),
            CornerRadius::same(14),
            Color32::from_rgba_unmultiplied(168, 160, 250, halo_alpha),
        );

        // 3. 主月光磨砂玻璃胶囊填充 + 贴合圆角的上亮下淡玻璃曲率光泽（0px 越出圆角）
        painter.rect_filled(
            capsule,
            radius,
            Color32::from_rgba_unmultiplied(238, 234, 255, 52),
        );
        crate::theme::paint_top_light(painter, capsule, 12, 1.0);

        // 4. 珠光细边 + 顶部 1px 玻璃厚度高光线
        painter.rect_stroke(
            capsule,
            radius,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(244, 240, 255, 126)),
            StrokeKind::Inside,
        );
        if capsule.width() > 26.0 {
            painter.line_segment(
                [
                    pos2(capsule.left() + 12.0, capsule.top() + 1.0),
                    pos2(capsule.right() - 12.0, capsule.top() + 1.0),
                ],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 98)),
            );
        }

        // 5. 左侧薰衣草星光竖条指示器（滑行时微微弹性伸展）
        let max_bar_h = capsule.height().max(4.0);
        let bar_h = (capsule.height() - 18.0).clamp(4.0, max_bar_h) + speed_norm * 4.0;
        let bar = Rect::from_min_size(
            pos2(capsule.left() - 8.0, capsule.center().y - bar_h * 0.5),
            vec2(3.0, bar_h),
        );
        painter.rect_filled(
            bar.expand(2.2),
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(185, 164, 245, (42.0 + 34.0 * speed_norm) as u8),
        );
        painter.rect_filled(bar, CornerRadius::same(2), Color32::from_rgb(185, 164, 245));

        capsule
    }
}

// ───────────────────────────── 3. 页面切换过渡状态机 ─────────────────────────────

/// 主内容区页面切换过渡状态机（默认 200ms `ease_out_cubic`）。
///
/// 切换页面时触发一层暗月紫星辉薄幕快速柔和淡出（alpha 70 → 0），并可配合
/// [`PageTransition::offset_y`] 给新页面加 `8px -> 0px` 轻盈上浮入场，彻底消除硬切割裂感。
#[derive(Clone, Copy, Debug)]
pub struct PageTransition {
    started_at: Option<f64>,
    duration: f64,
}

impl Default for PageTransition {
    fn default() -> Self {
        Self::new()
    }
}

impl PageTransition {
    /// 默认页面切换过渡时长（200ms）。
    pub const DEFAULT_DURATION_SECS: f64 = 0.20;

    /// 创建默认 200ms 页面过渡状态机（初始静止）。
    pub const fn new() -> Self {
        Self { started_at: None, duration: Self::DEFAULT_DURATION_SECS }
    }

    /// 创建自定义时长的页面过渡状态机（单位：秒）。
    pub const fn with_duration(duration_secs: f64) -> Self {
        Self { started_at: None, duration: duration_secs }
    }

    /// 在 `now`（通常是 `ctx.input(|i| i.time)`）触发一次 200ms 过渡。
    pub fn trigger(&mut self, now: f64) {
        self.started_at = if now.is_finite() { Some(now) } else { None };
    }

    /// 当前过渡是否仍在活跃期内。
    pub fn is_active(&self, now: f64) -> bool {
        let Some(start) = self.started_at else {
            return false;
        };
        if !now.is_finite() || !self.duration.is_finite() || self.duration <= 0.0 {
            return false;
        }
        let elapsed = now - start;
        elapsed >= 0.0 && elapsed + 1e-9 < self.duration
    }

    /// 当前过渡进度（应用 `ease_out_cubic`，范围 `0.0..=1.0`）。
    /// 未触发或已完成时返回 `1.0`。
    pub fn progress(&self, now: f64) -> f32 {
        let Some(start) = self.started_at else {
            return 1.0;
        };
        if !now.is_finite() || !self.duration.is_finite() || self.duration <= 0.0 {
            return 1.0;
        }
        let raw = ((now - start) / self.duration).clamp(0.0, 1.0) as f32;
        ease_out_cubic(raw)
    }

    /// 根据进度返回推荐的内容区微幅垂直入场偏移（像素：`8.0 * (1.0 - progress)`）。
    #[inline]
    pub fn offset_y(progress: f32) -> f32 {
        8.0 * (1.0 - sanitize_unit(progress))
    }

    /// 实例便捷方法：直接读取当前时刻的内容区垂直入场偏移。
    #[inline]
    pub fn current_offset_y(&self, now: f64) -> f32 {
        Self::offset_y(self.progress(now))
    }

    /// 在 `content_rect` 上绘制暗月紫星辉薄幕淡出层（alpha 从 70 平滑淡至 0）。
    pub fn paint_veil(painter: &Painter, content_rect: Rect, progress: f32) {
        let p = sanitize_unit(progress);
        if p >= 0.999 || content_rect.width() <= 0.5 || content_rect.height() <= 0.5 {
            return;
        }

        let fade = (1.0 - p).powf(1.25);
        let top_alpha = (70.0 * fade).round().clamp(0.0, 70.0) as u8;
        let bot_alpha = (46.0 * fade).round().clamp(0.0, 70.0) as u8;
        if top_alpha == 0 && bot_alpha == 0 {
            return;
        }

        let clipped = painter.with_clip_rect(content_rect.intersect(painter.clip_rect()));
        // 主暗月紫薄幕（上深下柔，自然融入月光/暗房双境）
        paint_vertical_gradient(
            &clipped,
            content_rect,
            Color32::from_rgba_unmultiplied(24, 20, 58, top_alpha),
            Color32::from_rgba_unmultiplied(40, 32, 86, bot_alpha),
        );

        // 顶部一缕极轻的薰衣草星辉扫光，增强「月纱揭幕」的流畅质感
        let shimmer_a = (26.0 * fade).round().clamp(0.0, 32.0) as u8;
        if shimmer_a > 0 {
            let band_h = (content_rect.height() * 0.22).clamp(24.0, 140.0);
            let shimmer_rect = Rect::from_min_max(
                content_rect.left_top(),
                pos2(content_rect.right(), content_rect.top() + band_h),
            );
            paint_vertical_gradient(
                &clipped,
                shimmer_rect,
                Color32::from_rgba_unmultiplied(185, 164, 245, shimmer_a),
                Color32::from_rgba_unmultiplied(185, 164, 245, 0),
            );
        }
    }

    /// 实例便捷方法：若过渡处于活跃期，自动绘制星辉薄幕并请求下一帧重绘。
    pub fn paint_if_active(
        &self,
        painter: &Painter,
        content_rect: Rect,
        now: f64,
        ctx: &egui::Context,
    ) -> bool {
        if !self.is_active(now) {
            return false;
        }
        let progress = self.progress(now);
        Self::paint_veil(painter, content_rect, progress);
        ctx.request_repaint();
        true
    }
}

// ───────────────────────────── 4. GPU 60fps Ken Burns 运镜 ─────────────────────────────

/// 纯 GPU 60fps 静态图 Ken Burns 运镜 UV 窗口计算器。
///
/// 支持以下运镜预设（大小写不敏感，兼容带/不带短横线）：
/// - `"none"`：完整静止画幅 `[0..1, 0..1]`；
/// - `"zoom-in"`：平滑推进至 `1.18x`；
/// - `"zoom-out"`：从 `1.18x` 平滑拉远至 `1.0x`；
/// - `"pan-left"`：在 `1.14x` 画幅下平滑向左摇镜；
/// - `"pan-right"`：在 `1.14x` 画幅下平滑向右摇镜。
///
/// 内置五次平滑起止 S 曲线（[`smootherstep`]），并严格钳位输出，保证 UV 永不越出 `[0, 1]`。
pub fn ken_burns_uv(motion: &str, progress: f32) -> Rect {
    let s = smootherstep(progress);
    let kind = motion.trim().to_ascii_lowercase();

    let (u0, v0, w, h) = match kind.as_str() {
        "zoom-in" | "zoomin" => {
            let scale = 1.0 + 0.18 * s;
            let inv = 1.0 / scale;
            ((1.0 - inv) * 0.5, (1.0 - inv) * 0.5, inv, inv)
        }
        "zoom-out" | "zoomout" => {
            let scale = 1.18 - 0.18 * s;
            let inv = 1.0 / scale;
            ((1.0 - inv) * 0.5, (1.0 - inv) * 0.5, inv, inv)
        }
        "pan-left" | "panleft" => {
            let inv = 1.0 / 1.14;
            let margin_u = 1.0 - inv;
            // 镜头左摇：取样窗口从右端滑向左端
            (margin_u * (1.0 - s), (1.0 - inv) * 0.5, inv, inv)
        }
        "pan-right" | "panright" => {
            let inv = 1.0 / 1.14;
            let margin_u = 1.0 - inv;
            // 镜头右摇：取样窗口从左端滑向右端
            (margin_u * s, (1.0 - inv) * 0.5, inv, inv)
        }
        _ => (0.0, 0.0, 1.0, 1.0),
    };

    let u_min = u0.clamp(0.0, 1.0);
    let v_min = v0.clamp(0.0, 1.0);
    let u_max = (u_min + w).clamp(u_min, 1.0);
    let v_max = (v_min + h).clamp(v_min, 1.0);
    Rect::from_min_max(pos2(u_min, v_min), pos2(u_max, v_max))
}

// ───────────────────────────── 5. GPU 实时视频转场合成器 ─────────────────────────────

/// 60fps GPU 实时视频转场合成器（零 FFmpeg 开销，供监视器片段交界处实时合成）。
///
/// 支持 `transition_kind`（兼容 kebab-case 与无短横线别名）：
/// - `"none"`：硬切
/// - `"fade"`：黑场淡入淡出
/// - `"dissolve"`：无暗沉线性交叉叠化
/// - `"wipe-left"`：自右向左擦除揭幕
/// - `"wipe-right"`：自左向右擦除揭幕
/// - `"slide-up"`：旧画上推离场、新画自底推入
/// - `"circle-open"`：纯 GPU 圆形纹理三角扇自中心光圈展开
/// - `"zoom-in"`：动感推镜叠化切换
pub fn paint_gpu_transition(
    painter: &Painter,
    frame_rect: Rect,
    from_tex: Option<(TextureId, Rect)>,
    to_tex: Option<(TextureId, Rect)>,
    transition_kind: &str,
    progress: f32,
) {
    if frame_rect.width() <= 0.5 || frame_rect.height() <= 0.5 {
        return;
    }

    let p = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 1.0 };
    let clipped = painter.with_clip_rect(frame_rect.intersect(painter.clip_rect()));
    let kind = transition_kind.trim().to_ascii_lowercase();

    match kind.as_str() {
        "fade" | "fadeblack" => {
            // 先铺深黑玄底，前半程淡出旧片段，后半程浮现新片段
            clipped.rect_filled(frame_rect, CornerRadius::ZERO, Color32::from_rgb(8, 9, 18));
            if p < 0.5 {
                let alpha = ease_in_out_cubic(1.0 - p * 2.0);
                paint_frame_layer(&clipped, frame_rect, from_tex, alpha);
            } else {
                let alpha = ease_in_out_cubic((p - 0.5) * 2.0);
                paint_frame_layer(&clipped, frame_rect, to_tex, alpha);
            }
        }
        "dissolve" => {
            // 数学精确无暗沉叠化：底层全不透明绘制 from，上层按 t 覆盖 to
            let t = smootherstep(p);
            if from_tex.is_some() {
                paint_frame_layer(&clipped, frame_rect, from_tex, 1.0);
                paint_frame_layer(&clipped, frame_rect, to_tex, t);
            } else {
                clipped.rect_filled(frame_rect, CornerRadius::ZERO, Color32::from_rgb(12, 14, 30));
                paint_frame_layer(&clipped, frame_rect, to_tex, t);
            }
        }
        "wipe-left" | "wipeleft" => {
            let t = ease_in_out_cubic(p);
            let split_x = frame_rect.right() - frame_rect.width() * t;
            paint_frame_layer(&clipped, frame_rect, from_tex, 1.0);
            let reveal_rect = Rect::from_min_max(
                pos2(split_x, frame_rect.top()),
                frame_rect.right_bottom(),
            );
            let reveal_clip = clipped.with_clip_rect(reveal_rect.intersect(clipped.clip_rect()));
            paint_frame_layer(&reveal_clip, frame_rect, to_tex, 1.0);
            paint_wipe_seam(&clipped, split_x, frame_rect.top(), frame_rect.bottom(), p);
        }
        "wipe-right" | "wiperight" => {
            let t = ease_in_out_cubic(p);
            let split_x = frame_rect.left() + frame_rect.width() * t;
            paint_frame_layer(&clipped, frame_rect, from_tex, 1.0);
            let reveal_rect = Rect::from_min_max(
                frame_rect.left_top(),
                pos2(split_x, frame_rect.bottom()),
            );
            let reveal_clip = clipped.with_clip_rect(reveal_rect.intersect(clipped.clip_rect()));
            paint_frame_layer(&reveal_clip, frame_rect, to_tex, 1.0);
            paint_wipe_seam(&clipped, split_x, frame_rect.top(), frame_rect.bottom(), p);
        }
        "slide-up" | "slideup" => {
            let t = ease_in_out_cubic(p);
            let dy = frame_rect.height() * t;
            let from_rect = frame_rect.translate(vec2(0.0, -dy));
            let to_rect = frame_rect.translate(vec2(0.0, frame_rect.height() - dy));
            paint_frame_layer(&clipped, from_rect, from_tex, 1.0);
            paint_frame_layer(&clipped, to_rect, to_tex, 1.0);
        }
        "circle-open" | "circleopen" => {
            let t = ease_in_out_cubic(p);
            paint_frame_layer(&clipped, frame_rect, from_tex, 1.0);
            let max_r = frame_rect.width().hypot(frame_rect.height()) * 0.52;
            let radius = max_r * t;
            if radius > 0.5 {
                if let Some((to_id, to_uv)) = to_tex {
                    paint_textured_circle(&clipped, frame_rect, to_id, to_uv, radius);
                } else {
                    clipped.circle_filled(
                        frame_rect.center(),
                        radius,
                        Color32::from_rgb(14, 16, 36),
                    );
                }
                let rim_vis = (p * PI).sin().clamp(0.0, 1.0);
                if rim_vis > 0.02 {
                    clipped.circle_stroke(
                        frame_rect.center(),
                        radius,
                        Stroke::new(
                            1.5,
                            Color32::from_rgba_unmultiplied(214, 202, 255, (110.0 * rim_vis) as u8),
                        ),
                    );
                }
            }
        }
        "zoom-in" | "zoomin" => {
            let t = ease_in_out_cubic(p);
            // 旧画面向前推进放大
            let from_scale = 1.0 + 0.32 * t;
            let from_rect = Rect::from_center_size(frame_rect.center(), frame_rect.size() * from_scale);
            paint_frame_layer(&clipped, from_rect, from_tex, 1.0);

            // 新画面自中心顺势放大落位并平滑叠化
            let to_scale = 0.80 + 0.20 * t;
            let to_rect = Rect::from_center_size(frame_rect.center(), frame_rect.size() * to_scale);
            let to_alpha = smootherstep(p);
            paint_frame_layer(&clipped, to_rect, to_tex, to_alpha);
        }
        _ => {
            // "none" 或未知类型：干脆硬切
            if p < 0.5 {
                paint_frame_layer(&clipped, frame_rect, from_tex.or(to_tex), 1.0);
            } else {
                paint_frame_layer(&clipped, frame_rect, to_tex.or(from_tex), 1.0);
            }
        }
    }
}

// ───────────────────────────── 内部 GPU 绘制辅助 ─────────────────────────────

fn paint_frame_layer(
    painter: &Painter,
    rect: Rect,
    tex: Option<(TextureId, Rect)>,
    alpha: f32,
) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 0 {
        return;
    }
    if let Some((id, uv)) = tex {
        let tint = Color32::from_rgba_unmultiplied(255, 255, 255, a);
        painter.image(id, rect, uv, tint);
    } else {
        painter.rect_filled(
            rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(16, 18, 40, a),
        );
    }
}

fn paint_wipe_seam(painter: &Painter, x: f32, top: f32, bottom: f32, progress: f32) {
    let vis = (progress * PI).sin().clamp(0.0, 1.0);
    if vis <= 0.02 {
        return;
    }
    painter.line_segment(
        [pos2(x, top), pos2(x, bottom)],
        Stroke::new(
            1.6,
            Color32::from_rgba_unmultiplied(226, 218, 255, (118.0 * vis) as u8),
        ),
    );
}

/// 纯 GPU 圆形纹理三角扇：每个顶点的 UV 精确反算自 `frame_rect`，
/// 配合外部 `frame_rect` 裁剪区实现丝滑 60fps 圆形光圈揭幕。
fn paint_textured_circle(
    painter: &Painter,
    frame_rect: Rect,
    tex_id: TextureId,
    tex_uv: Rect,
    radius: f32,
) {
    const SEGMENTS: usize = 64;
    let center = frame_rect.center();
    let inv_w = 1.0 / frame_rect.width().max(1.0);
    let inv_h = 1.0 / frame_rect.height().max(1.0);

    let map_uv = |pos: Pos2| -> Pos2 {
        let nx = (pos.x - frame_rect.left()) * inv_w;
        let ny = (pos.y - frame_rect.top()) * inv_h;
        pos2(
            tex_uv.left() + nx * tex_uv.width(),
            tex_uv.top() + ny * tex_uv.height(),
        )
    };

    let mut mesh = Mesh::default();
    mesh.texture_id = tex_id;
    mesh.vertices.reserve(SEGMENTS + 2);
    mesh.indices.reserve(SEGMENTS * 3);

    mesh.vertices.push(Vertex {
        pos: center,
        uv: map_uv(center),
        color: Color32::WHITE,
    });
    for step in 0..=SEGMENTS {
        let angle = TAU * (step as f32 / SEGMENTS as f32);
        let (sa, ca) = angle.sin_cos();
        let pos = center + vec2(ca * radius, sa * radius);
        mesh.vertices.push(Vertex {
            pos,
            uv: map_uv(pos),
            color: Color32::WHITE,
        });
    }
    for step in 0..SEGMENTS {
        let a = 1 + step as u32;
        mesh.add_triangle(0, a, a + 1);
    }
    painter.add(Shape::mesh(mesh));
}

fn paint_vertical_gradient(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    if rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

// ───────────────────────────── 单元测试 ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_snappy_reaches_target_with_subtle_overshoot_and_settles() {
        let mut spring = Spring1D::snappy(0.0);
        let mut peak = 0.0f32;
        let mut settled = false;
        for _ in 0..120 {
            let moving = spring.step(100.0, 1.0 / 60.0);
            peak = peak.max(spring.value);
            if !moving {
                settled = true;
                break;
            }
        }
        assert!(settled, "snappy 弹簧应在 2 秒内收敛归位");
        assert_eq!(spring.value, 100.0);
        assert_eq!(spring.velocity, 0.0);
        assert!(peak > 100.5 && peak < 110.0, "snappy 应有轻盈过冲，实测 peak={peak}");
        assert!(!spring.step(100.0, 1.0 / 60.0), "收敛后应返回 false");
    }

    #[test]
    fn spring_gentle_converges_monotonically_without_overshoot() {
        let mut spring = Spring1D::gentle(0.0);
        let mut prev = 0.0f32;
        let mut settled = false;
        for _ in 0..180 {
            let moving = spring.step(1.0, 1.0 / 60.0);
            assert!(
                spring.value >= prev - 1e-5,
                "gentle 弹簧应单调递增: prev={prev}, now={}",
                spring.value
            );
            assert!(spring.value <= 1.0001, "gentle 弹簧不应过冲: {}", spring.value);
            prev = spring.value;
            if !moving {
                settled = true;
                break;
            }
        }
        assert!(settled, "gentle 弹簧应在 3 秒内收敛");
        assert_eq!(spring.value, 1.0);
    }

    #[test]
    fn spring_substepping_handles_huge_dt_without_explosion() {
        let mut spring = Spring1D::snappy(0.0);
        // 传入极大帧间隔（如窗口休眠恢复），内部子步分解保证绝不数值爆炸
        let _ = spring.step(200.0, 0.5);
        assert!(spring.value.is_finite() && spring.velocity.is_finite());
        assert!(
            spring.value > 180.0 && spring.value < 220.0,
            "大 dt 子步积分应稳定贴近目标: value={}",
            spring.value
        );

        let mut extreme = Spring1D::new(0.0, 1200.0, 40.0);
        let _ = extreme.step(50.0, 10.0);
        assert!(extreme.value.is_finite() && extreme.velocity.is_finite());
    }

    #[test]
    fn spring_is_framerate_independent_between_60hz_and_120hz() {
        let mut s60 = Spring1D::snappy(0.0);
        let mut s120 = Spring1D::snappy(0.0);
        for _ in 0..12 {
            s60.step(100.0, 1.0 / 60.0);
        }
        for _ in 0..24 {
            s120.step(100.0, 1.0 / 120.0);
        }
        assert!(
            (s60.value - s120.value).abs() < 0.15,
            "60Hz({}) 与 120Hz({}) 在 0.2s 时刻位置应高度一致",
            s60.value,
            s120.value
        );
    }

    #[test]
    fn nav_rail_spring_snaps_on_first_frame_and_glides_on_switch() {
        let ctx = egui::Context::default();
        let mut rail = NavRailSpring::new();
        let tab0 = Rect::from_min_size(pos2(14.0, 60.0), vec2(176.0, 40.0));
        let tab3 = Rect::from_min_size(pos2(14.0, 192.0), vec2(176.0, 40.0));

        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            let first = rail.paint_rail_capsule(&painter, tab0, 1.0 / 60.0, ctx);
            assert!((first.top() - tab0.top()).abs() < 1e-4, "首帧应直接贴合不坠落");
            assert!(!rail.is_moving(tab0));

            // 切换到第 4 项后应平滑启程而非一步跳达
            let next = rail.paint_rail_capsule(&painter, tab3, 1.0 / 60.0, ctx);
            assert!(next.top() > tab0.top() && next.top() < tab3.top());
            assert!(rail.is_moving(tab3));

            for _ in 0..120 {
                rail.paint_rail_capsule(&painter, tab3, 1.0 / 60.0, ctx);
            }
            let final_rect = rail.current_rect(tab3);
            assert!((final_rect.top() - tab3.top()).abs() < 0.01);
            assert!(!rail.is_moving(tab3));
        });
    }

    #[test]
    fn page_transition_tracks_200ms_ease_out_cubic_lifecycle() {
        let mut tr = PageTransition::new();
        assert!(!tr.is_active(10.0));
        assert_eq!(tr.progress(10.0), 1.0);
        assert_eq!(PageTransition::offset_y(1.0), 0.0);

        tr.trigger(10.0);
        assert!(tr.is_active(10.0));
        assert!((tr.progress(10.0) - 0.0).abs() < 1e-6);
        assert!((PageTransition::offset_y(0.0) - 8.0).abs() < 1e-6);

        // 100ms（半程）：ease_out_cubic(0.5) = 1 - 0.125 = 0.875
        assert!(tr.is_active(10.10));
        assert!((tr.progress(10.10) - 0.875).abs() < 1e-4);

        // 200ms 后结束
        assert!(!tr.is_active(10.20));
        assert_eq!(tr.progress(10.25), 1.0);
    }

    #[test]
    fn ken_burns_uv_stays_within_unit_bounds_and_matches_directions() {
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        assert_eq!(ken_burns_uv("none", 0.5), full);

        // zoom-in：从 1.0x 推进到 1.18x（窗口缩小为 1/1.18）
        let zi_start = ken_burns_uv("zoom-in", 0.0);
        let zi_end = ken_burns_uv("zoom-in", 1.0);
        assert!((zi_start.width() - 1.0).abs() < 1e-5);
        assert!((zi_end.width() - (1.0 / 1.18)).abs() < 1e-4);

        // zoom-out：从 1.18x 拉远到 1.0x
        let zo_start = ken_burns_uv("zoom-out", 0.0);
        let zo_end = ken_burns_uv("zoom-out", 1.0);
        assert!((zo_start.width() - (1.0 / 1.18)).abs() < 1e-4);
        assert!((zo_end.width() - 1.0).abs() < 1e-5);

        // pan-left / pan-right 方向相反且宽高均为 1/1.14
        let pl0 = ken_burns_uv("pan-left", 0.0);
        let pl1 = ken_burns_uv("pan-left", 1.0);
        assert!(pl0.left() > pl1.left(), "pan-left 取样窗应向左移");
        assert!((pl0.width() - (1.0 / 1.14)).abs() < 1e-4);

        let pr0 = ken_burns_uv("pan-right", 0.0);
        let pr1 = ken_burns_uv("pan-right", 1.0);
        assert!(pr1.left() > pr0.left(), "pan-right 取样窗应向右移");

        // 极端输入也绝不越界 [0, 1]
        for motion in ["none", "zoom-in", "zoom-out", "pan-left", "pan-right", "unknown"] {
            for p in [-5.0, 0.0, 0.25, 0.5, 0.75, 1.0, 9.0, f32::NAN] {
                let uv = ken_burns_uv(motion, p);
                assert!(uv.left() >= 0.0 && uv.top() >= 0.0, "{motion} p={p} uv={uv:?}");
                assert!(uv.right() <= 1.0 && uv.bottom() <= 1.0, "{motion} p={p} uv={uv:?}");
                assert!(uv.width() > 0.0 && uv.height() > 0.0);
            }
        }
    }

    #[test]
    fn gpu_transitions_render_all_modes_cleanly() {
        let ctx = egui::Context::default();
        let frame = Rect::from_min_size(pos2(40.0, 40.0), vec2(640.0, 360.0));
        let full_uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let from = Some((TextureId::Managed(1), full_uv));
        let to = Some((TextureId::Managed(2), full_uv));

        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            for kind in [
                "none",
                "fade",
                "dissolve",
                "wipe-left",
                "wipe-right",
                "slide-up",
                "circle-open",
                "zoom-in",
            ] {
                for p in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    paint_gpu_transition(&painter, frame, from, to, kind, p);
                    paint_gpu_transition(&painter, frame, None, to, kind, p);
                    paint_gpu_transition(&painter, frame, from, None, kind, p);
                }
            }
            PageTransition::paint_veil(&painter, frame, 0.3);
            PageTransition::paint_veil(&painter, frame, 1.0);
        });
    }
}
