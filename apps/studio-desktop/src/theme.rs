//! 液态玻璃视觉层：把 20-档案/液态玻璃面板规范.md 的视觉语言翻译到 egui。
//!
//! 规范里的四条铁律直接对应这里的四个函数：
//! 1. 玻璃与文字成对定义 —— 全部 token 集中在本文件，字号/明度不散落在绘制代码里。
//! 2. 玻璃感不靠真毛玻璃 —— egui 没有 backdrop-filter，靠半透明填充 + 顶部内高光 + 边缘亮线 + 大而散的外投影。
//! 3. 背景必须存在 —— 玻璃是"透"出来的；纯色底上叠半透明块只会变脏。`paint_backdrop` 负责铺一层有光的深底。
//! 4. 当前桌面端不提供动效开关；静态绘制避免无效控件暗示存在动画。

// 本 crate 只依赖 eframe，egui 通过它重导出；直接用 egui:: 会报 E0432。
use eframe::egui;
use egui::{Color32, CornerRadius, Rect, Stroke};

/// 深色玻璃面（成对：玻璃深 → 字浅）
// 取自本机 dsh-image-gen（丹房/画廊）的深色档实测值，不是凭印象调的：
//   panel hsl(235 6.8% 13.5%)、text-0 hsl(0 9% 94%)、text-1 hsl(0 0% 85%)、text-3 hsl(204 4% 75%)
// ★ 月光（Moonlight）主题配色：
//   深靛夜空 → 薰衣草雾，白色磨砂玻璃 + 珠光白边，珍珠白 / 淡紫文字，长春花蓝 / 薰衣草强调。
//   从早期中性深灰工具配色演进为沉浸式月影清辉视觉风格。
pub const INK: Color32 = Color32::from_rgb(244, 242, 255);
pub const DIM: Color32 = Color32::from_rgb(214, 210, 240);
pub const FAINT: Color32 = Color32::from_rgb(169, 166, 207);

/// 语义色
// 饱和度压一档：月光底上原来的亮黄 / 亮绿太刺眼（审计：WARN 比参考实现饱和）
pub const OK: Color32 = Color32::from_rgb(110, 224, 190);
pub const WARN: Color32 = Color32::from_rgb(240, 200, 120);
pub const ERR: Color32 = Color32::from_rgb(255, 140, 160);
pub const PENDING: Color32 = Color32::from_rgb(142, 166, 255);
/// 丹房的主色：hsl(217 89% 61%)
// 月光版：长春花蓝
pub const ACCENT: Color32 = Color32::from_rgb(142, 166, 255);
/// 薰衣草：次强调（主按钮渐变终点、标题星芒）
pub const LAVENDER: Color32 = Color32::from_rgb(185, 164, 245);
/// 紫：选中 / 进度
pub const VIOLET: Color32 = Color32::from_rgb(156, 124, 240);

/// 玻璃填充。规范要求半透明，且在白玻璃上"想浮起来"要加深色低透明度；
/// 这里是深玻璃，同理反向处理：想浮起来就加浅色低透明度。
// 玻璃底＝丹房 panel 的 hsl(235 6.8% 13.5%) 取半透明，冷而不发蓝紫
// ★ 这里必须传"已乘 alpha"的值：from_rgba_premultiplied 是 const，from_rgba_unmultiplied 不是。
// 注释里同时写出对应的未乘颜色，方便以后改。
// ★ alpha 是关键：原来 @205 几乎是实心深灰板，背后的光一点透不出来，
// 于是整屏看着平平的、发闷。液态玻璃要"透"，深色档的经验区间是 150–175。
// ★ 月光版是**白玻璃**：浅色低透明度叠在深靛底上读作磨砂。
//   白玻璃 alpha 超过 ~70 会发灰、压低白字对比度；低于 ~30 又看不出是块玻璃。
pub const GLASS: Color32 = Color32::from_rgba_premultiplied(35, 34, 42, 40);     // (226,222,255) @40
pub const GLASS_HI: Color32 = Color32::from_rgba_premultiplied(52, 51, 60, 60);  // (222,218,255) @60
// 凹槽（输入框）反过来用深靛压暗，读作「凹进去」，白字照样清楚
pub const GLASS_LO: Color32 = Color32::from_rgba_premultiplied(12, 11, 31, 130);  // (24,22,60) @130
/// 描边只取 11% —— 丹房的 border-l2 就是 color-mix(currentColor 11%)
// 月光版：珠光白边（参考图每块玻璃都有一圈细亮边）
pub const EDGE: Color32 = Color32::from_rgba_premultiplied(62, 62, 70, 70);    // (230,228,255) @70
/// 顶部内高光：玻璃的"厚度"来自这一条 1px 亮线
pub const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(34, 34, 34, 34);  // 白 @34

// 收一档：审计里参考实现卡片 10–12，我们 18 偏大；玻璃风格留 16
pub const RADIUS_CARD: u8 = 16;
pub const RADIUS_PANEL: u8 = 20;
pub const RADIUS_SMALL: u8 = 12;

/// 一块玻璃：填充 + 边缘 + 顶部内高光 + 大而散的外投影。
pub struct Glass {
    pub fill: Color32,
    pub radius: u8,
    pub glow: bool,
}

impl Glass {
    pub fn card() -> Self { Self { fill: GLASS, radius: RADIUS_CARD, glow: false } }
    pub fn raised() -> Self { Self { fill: GLASS_HI, radius: RADIUS_CARD, glow: true } }
    pub fn sunken() -> Self { Self { fill: GLASS_LO, radius: RADIUS_SMALL, glow: false } }
    pub fn panel() -> Self { Self { fill: GLASS, radius: RADIUS_PANEL, glow: false } }

    /// 叠在毛玻璃底板上绘制：先透出底板的模糊内容，再压玻璃色。
    pub fn draw_over(&self, painter: &egui::Painter, rect: Rect, screen: Rect, backdrop: &Backdrop) {
        if backdrop.is_ready() {
            let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
            backdrop.paint(&clipped, rect, screen);
        }
        self.draw(painter, rect);
    }

    pub fn draw(&self, painter: &egui::Painter, rect: Rect) {
        let radius = CornerRadius::same(self.radius);
        // 外投影：大、散、低透明度 —— 规范里"大而散的外投影"是玻璃厚度的第三个来源。
        // ★ 原来是只有 raised 才投影，于是大面积卡片全是贴纸感；现在每块玻璃都有，
        //   强弱由 glow 决定。三层叠出"由近到远"的弥散：近层窄而深，远层宽而淡。
        let (near, mid, far) = if self.glow { (70u8, 40, 22) } else { (44, 24, 13) };
        for (spread, alpha) in [(1.5f32, near), (6.0, mid), (16.0, far)] {
            painter.rect_filled(
                rect.expand(spread),
                CornerRadius::same(self.radius.saturating_add(spread.min(20.0) as u8)),
                Color32::from_rgba_unmultiplied(10, 8, 36, alpha),
            );
        }
        painter.rect_filled(rect, radius, self.fill);
        // 边缘描边：外侧一圈极淡的暗边，压住玻璃与背景的交界
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
        // ① 顶部内高光 —— 整块玻璃最亮的一条，厚度全靠它
        //    严格藏在左右圆角切点之间，避免窄卡上越出圆角
        let hi = 1.0;
        let r = (self.radius as f32).min(rect.width() * 0.5).min(rect.height() * 0.5);
        if rect.width() > r * 2.0 + 1.0 {
            painter.line_segment(
                [egui::pos2(rect.left() + r, rect.top() + hi),
                 egui::pos2(rect.right() - r, rect.top() + hi)],
                Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 46)),
            );
        }
        // ② 左右厚度：极淡的竖向亮线，只在上下各留出圆角
        if rect.height() > r * 2.0 + 1.0 {
            for x in [rect.left() + hi, rect.right() - hi] {
                painter.line_segment(
                    [egui::pos2(x, rect.top() + r),
                     egui::pos2(x, rect.bottom() - r)],
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 16)),
                );
            }
        }
        // ③ 底部暗线：玻璃下沿的收口，没有它玻璃会像贴纸
        if rect.width() > r * 2.0 + 1.0 {
            painter.line_segment(
                [egui::pos2(rect.left() + r, rect.bottom() - hi),
                 egui::pos2(rect.right() - r, rect.bottom() - hi)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 0, 0, 62)),
            );
        }
    }
}

/// 背景：竖向渐变 + 两团大光斑。
/// 玻璃没有底可透就会变成一块脏灰，这一层是整套观感的地基。
pub fn paint_backdrop(painter: &egui::Painter, rect: Rect, time: f64, motion: bool, hero: Option<&egui::TextureHandle>) {
    paint_backdrop_with(
        painter,
        rect,
        time,
        motion,
        hero,
        Color32::from_rgba_unmultiplied(16, 14, 46, 175),
        false,
    );
}

/// 可定制遮罩透明度与左偏构图的背景渲染，方便首页展示「左人物 + 右星空」。
pub fn paint_backdrop_with(
    painter: &egui::Painter,
    rect: Rect,
    time: f64,
    motion: bool,
    hero: Option<&egui::TextureHandle>,
    scrim: Color32,
    align_left: bool,
) {
    let darkroom = ((scrim.a() as f32 - 118.0) / 96.0).clamp(0.0, 1.0);
    paint_backdrop_living(
        painter,
        rect,
        time,
        motion,
        hero,
        darkroom,
        egui::Vec2::ZERO,
        0.0,
        align_left,
    );
}

/// 活态双境背景渲染：「月下书房」（darkroom=0）↔「玄青暗房」（darkroom=1）平滑过渡，
/// 叠加 3D 视差立绘、三维透视星空粒子场与轻盈滑翔的月光蝶影。
#[allow(clippy::too_many_arguments)]
pub fn paint_backdrop_living(
    painter: &egui::Painter,
    rect: Rect,
    time: f64,
    motion: bool,
    hero: Option<&egui::TextureHandle>,
    darkroom: f32,
    parallax: egui::Vec2,
    activity: f32,
    align_left: bool,
) {
    let dr = darkroom.clamp(0.0, 1.0);
    let act = activity.clamp(0.0, 1.0);
    let px = parallax.x.clamp(-1.0, 1.0);
    let py = parallax.y.clamp(-1.0, 1.0);

    // 底层夜空：书房偏靛紫，暗房收敛为近中性的玄青深墨，不抢画作色彩
    let top = lerp_color(Color32::from_rgb(20, 20, 54), Color32::from_rgb(10, 12, 22), dr);
    let bottom = lerp_color(Color32::from_rgb(40, 36, 88), Color32::from_rgb(16, 18, 32), dr);
    let mut mesh = egui::Mesh::default();
    let idx = mesh.vertices.len() as u32;
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_top(), uv: egui::Pos2::ZERO, color: top });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_top(), uv: egui::Pos2::ZERO, color: top });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_bottom(), uv: egui::Pos2::ZERO, color: bottom });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_bottom(), uv: egui::Pos2::ZERO, color: bottom });
    mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx, idx + 2, idx + 3]);
    painter.add(egui::Shape::mesh(mesh));

    if let Some(texture) = hero {
        let image = texture.size_vec2();
        // 微微放大 2.4% 留出视差平移余量，避免边缘露底
        let shift_scale = (1.0 - dr * 0.65) * if motion { 1.0 } else { 0.0 };
        let hero_rect = rect
            .expand2(egui::vec2(rect.width() * 0.015, rect.height() * 0.015))
            .translate(egui::vec2(-px * 11.0 * shift_scale, -py * 7.0 * shift_scale));
        let target_aspect = hero_rect.width() / hero_rect.height().max(1.0);
        let image_aspect = image.x / image.y.max(1.0);
        let uv = if image_aspect > target_aspect {
            let crop = target_aspect / image_aspect;
            if align_left {
                Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(crop, 1.0))
            } else {
                Rect::from_min_max(egui::pos2((1.0 - crop) * 0.5, 0.0), egui::pos2((1.0 + crop) * 0.5, 1.0))
            }
        } else {
            let crop = image_aspect / target_aspect;
            Rect::from_min_max(egui::pos2(0.0, (1.0 - crop) * 0.5), egui::pos2(1.0, (1.0 + crop) * 0.5))
        };
        let clipped = painter.with_clip_rect(rect);
        clipped.image(texture.id(), hero_rect, uv, Color32::WHITE);

        let veil_rgb = lerp_color(Color32::from_rgb(18, 16, 48), Color32::from_rgb(10, 12, 22), dr);
        let base_a = (112.0 + dr * 114.0).clamp(0.0, 245.0) as u8;
        if align_left {
            let left_a = base_a.saturating_sub(((1.0 - dr) * 44.0) as u8);
            let right_a = base_a.saturating_add(((1.0 - dr) * 42.0) as u8);
            let left_veil = Color32::from_rgba_unmultiplied(veil_rgb.r(), veil_rgb.g(), veil_rgb.b(), left_a);
            let mid_veil = Color32::from_rgba_unmultiplied(veil_rgb.r(), veil_rgb.g(), veil_rgb.b(), base_a);
            let right_veil = Color32::from_rgba_unmultiplied(veil_rgb.r(), veil_rgb.g(), veil_rgb.b(), right_a);
            let split_x = rect.left() + rect.width() * 0.42;
            let mut gradient = egui::Mesh::default();
            let base = gradient.vertices.len() as u32;
            gradient.vertices.push(egui::epaint::Vertex { pos: rect.left_top(), uv: egui::Pos2::ZERO, color: left_veil });
            gradient.vertices.push(egui::epaint::Vertex { pos: egui::pos2(split_x, rect.top()), uv: egui::Pos2::ZERO, color: mid_veil });
            gradient.vertices.push(egui::epaint::Vertex { pos: rect.right_top(), uv: egui::Pos2::ZERO, color: right_veil });
            gradient.vertices.push(egui::epaint::Vertex { pos: rect.left_bottom(), uv: egui::Pos2::ZERO, color: left_veil });
            gradient.vertices.push(egui::epaint::Vertex { pos: egui::pos2(split_x, rect.bottom()), uv: egui::Pos2::ZERO, color: mid_veil });
            gradient.vertices.push(egui::epaint::Vertex { pos: rect.right_bottom(), uv: egui::Pos2::ZERO, color: right_veil });
            gradient.indices.extend_from_slice(&[
                base, base + 1, base + 4, base, base + 4, base + 3,
                base + 1, base + 2, base + 5, base + 1, base + 5, base + 4,
            ]);
            painter.add(egui::Shape::mesh(gradient));
        } else {
            painter.rect_filled(
                rect,
                0.0,
                Color32::from_rgba_unmultiplied(veil_rgb.r(), veil_rgb.g(), veil_rgb.b(), base_a),
            );
        }
    }

    // 呼吸月晕：书房里清透，暗房下轻敛；有生成任务时脉动唤醒
    let breath = if motion { (time * (0.7 + act as f64 * 1.6)).sin() as f32 * 0.5 + 0.5 } else { 0.5 };
    let glow_scale = (1.0 - dr * 0.62) * (0.85 + 0.25 * breath + 0.35 * act);
    paint_glow(
        painter,
        rect,
        0.18 + px * 0.03,
        0.06 + py * 0.02,
        0.54 + breath * 0.04,
        Color32::from_rgba_unmultiplied(130, 156, 255, (58.0 * glow_scale).min(120.0) as u8),
    );
    paint_glow(
        painter,
        rect,
        0.78 - px * 0.025,
        0.72 - py * 0.02,
        0.44 + act * 0.08,
        Color32::from_rgba_unmultiplied(178, 146, 248, (44.0 * glow_scale).min(110.0) as u8),
    );

    if motion {
        paint_starfield_3d(painter, rect, time, egui::vec2(px, py), dr, act);
    }
}

/// 三维透视星空粒子与月光折纸蝶（纯 GPU Mesh / 矢量化，60fps 零卡顿）。
pub fn paint_starfield_3d(
    painter: &egui::Painter,
    rect: Rect,
    time: f64,
    parallax: egui::Vec2,
    darkroom: f32,
    activity: f32,
) {
    let clipped = painter.with_clip_rect(rect);
    let center = rect.center();
    let half_w = rect.width() * 0.5;
    let half_h = rect.height() * 0.5;
    let speed = 0.032 + activity as f64 * 0.085;
    let vis_scale = 1.0 - darkroom * 0.68;

    // 56 颗三维纵深星尘
    for i in 0u32..56 {
        let h1 = star_hash(i.wrapping_mul(73) ^ 0x9e37_79b9);
        let h2 = star_hash(i.wrapping_mul(191) ^ 0x517c_c1b7);
        let h3 = star_hash(i.wrapping_mul(317) ^ 0x2c1b_3c6d);
        // 3D 世界坐标 x,y ∈ [-1.35, 1.35]，z ∈ [0.06, 1.06] 向镜头缓缓漂移
        let wx = (h1 * 2.0 - 1.0) * 1.35;
        let wy = (h2 * 2.0 - 1.0) * 1.25;
        let z = ((h3 as f64 - time * speed * (0.65 + (i % 5) as f64 * 0.14)).rem_euclid(1.0) + 0.08) as f32;
        let inv_z = 0.42 / z;
        // 鼠标 3D 视差：近星偏移大，远星几乎不动
        let sx = center.x + (wx * inv_z - parallax.x * 0.075 * inv_z) * half_w;
        let sy = center.y + (wy * inv_z - parallax.y * 0.055 * inv_z) * half_h;
        let pos = egui::pos2(sx, sy);
        if !rect.expand(12.0).contains(pos) {
            continue;
        }
        let depth_fade = ((1.08 - z) * 1.15).clamp(0.0, 1.0) * ((z - 0.08) / 0.16).clamp(0.0, 1.0);
        let twinkle = ((time * (1.2 + (i % 7) as f64 * 0.35) + i as f64 * 1.7).sin() as f32 * 0.35 + 0.65).clamp(0.25, 1.0);
        let alpha = (depth_fade * twinkle * vis_scale * (165.0 + activity * 55.0)).clamp(0.0, 235.0) as u8;
        if alpha < 8 {
            continue;
        }
        let base_rgb = match i % 4 {
            0 => Color32::from_rgb(240, 242, 255),
            1 => Color32::from_rgb(154, 192, 255),
            2 => Color32::from_rgb(200, 174, 255),
            _ => Color32::from_rgb(176, 224, 255),
        };
        let radius = (0.7 + (1.0 - z) * 1.75).clamp(0.7, 2.6);
        let col = Color32::from_rgba_unmultiplied(base_rgb.r(), base_rgb.g(), base_rgb.b(), alpha);
        if i % 9 == 0 && radius > 1.5 {
            // 稀疏的近景微星绘成精致四芒星
            clipped.circle_filled(
                pos,
                radius * 2.4,
                Color32::from_rgba_unmultiplied(base_rgb.r(), base_rgb.g(), base_rgb.b(), alpha / 5),
            );
            let arm = radius * 3.0;
            let thin = Stroke::new(0.9_f32, Color32::from_rgba_unmultiplied(base_rgb.r(), base_rgb.g(), base_rgb.b(), (alpha as f32 * 0.85) as u8));
            clipped.line_segment([egui::pos2(pos.x - arm, pos.y), egui::pos2(pos.x + arm, pos.y)], thin);
            clipped.line_segment([egui::pos2(pos.x, pos.y - arm), egui::pos2(pos.x, pos.y + arm)], thin);
            clipped.circle_filled(pos, radius * 0.65, col);
        } else {
            clipped.circle_filled(pos, radius, col);
        }
        // 生成任务期间，近星拉出一缕极细星尘尾迹
        if activity > 0.15 && z < 0.55 {
            let prev_inv = 0.42 / (z + 0.04);
            let prev = egui::pos2(
                center.x + (wx * prev_inv - parallax.x * 0.075 * prev_inv) * half_w,
                center.y + (wy * prev_inv - parallax.y * 0.055 * prev_inv) * half_h,
            );
            clipped.line_segment(
                [prev, pos],
                Stroke::new(0.9_f32, Color32::from_rgba_unmultiplied(185, 168, 255, ((alpha as f32) * 0.45 * activity) as u8)),
            );
        }
    }

    // 3 只 3D 月光折纸蝶（仅在月下书房/半暗房下轻盈穿梭，纯暗房退隐）
    let bfly_vis = ((0.75 - darkroom) / 0.75).clamp(0.0, 1.0);
    if bfly_vis > 0.05 {
        const ORBITS: [(f64, f64, f64, f32, f32, f32); 3] = [
            // (speed, phase_x, phase_y, cx, cy, size)
            (0.24, 0.3, 1.1, 0.36, 0.28, 12.0),
            (0.19, 2.4, 0.5, 0.62, 0.58, 9.5),
            (0.29, 4.1, 2.2, 0.24, 0.72, 10.5),
        ];
        for (idx, (spd, px0, py0, cx, cy, size)) in ORBITS.iter().enumerate() {
            let t = time * spd;
            let bx = rect.left() + rect.width() * (cx + 0.11 * (t + px0).sin() as f32 - parallax.x * 0.025);
            let by = rect.top() + rect.height() * (cy + 0.07 * (t * 1.35 + py0).cos() as f32 - parallax.y * 0.018);
            let vx = (t + px0).cos() as f32 * 0.11;
            let vy = -(t * 1.35 + py0).sin() as f32 * 0.07 * 1.35;
            let heading = vy.atan2(vx) * 0.35;
            let flap = ((time * (5.2 + idx as f64 * 1.1) + idx as f64 * 2.0).sin() as f32).abs().clamp(0.22, 1.0);
            paint_luminous_butterfly(&clipped, egui::pos2(bx, by), *size, heading, flap, bfly_vis * (0.72 + activity * 0.25));
        }
    }
}

fn star_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / 16_777_215.0
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Color32::from_rgba_unmultiplied(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

/// 对已预乘 alpha 的玻璃底色做逐通道线性插值（避免 `GLASS` ↔ `GLASS_HI` 硬切换跳变）。
fn lerp_color_premultiplied(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Color32::from_rgba_premultiplied(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

/// 轻盈发光月光折纸蝶（双翅透视扇动 + 柔晕）。
pub fn paint_luminous_butterfly(
    painter: &egui::Painter,
    center: egui::Pos2,
    size: f32,
    angle: f32,
    flap: f32,
    alpha_scale: f32,
) {
    let (sa, ca) = angle.sin_cos();
    let rot = |x: f32, y: f32| -> egui::Pos2 {
        egui::pos2(center.x + x * ca - y * sa, center.y + x * sa + y * ca)
    };
    let a_wing = (155.0 * alpha_scale).clamp(0.0, 255.0) as u8;
    let a_edge = (225.0 * alpha_scale).clamp(0.0, 255.0) as u8;
    let wing_top = Color32::from_rgba_unmultiplied(156, 184, 255, a_wing);
    let wing_tip = Color32::from_rgba_unmultiplied(210, 182, 255, a_edge);
    let wing_lo = Color32::from_rgba_unmultiplied(138, 130, 240, (a_wing as f32 * 0.72) as u8);

    // 极淡光晕
    painter.circle_filled(
        center,
        size * 1.45,
        Color32::from_rgba_unmultiplied(166, 174, 255, (28.0 * alpha_scale) as u8),
    );

    let mut mesh = egui::Mesh::default();
    for side in [-1.0_f32, 1.0_f32] {
        let sx = side * flap;
        // 上翅三角形
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(rot(0.0, -size * 0.1), wing_top);
        mesh.colored_vertex(rot(sx * size * 1.08, -size * 0.78), wing_tip);
        mesh.colored_vertex(rot(sx * size * 0.72, size * 0.12), wing_top);
        mesh.add_triangle(base, base + 1, base + 2);
        // 下翅三角形
        let base2 = mesh.vertices.len() as u32;
        mesh.colored_vertex(rot(0.0, size * 0.05), wing_lo);
        mesh.colored_vertex(rot(sx * size * 0.68, size * 0.18), wing_top);
        mesh.colored_vertex(rot(sx * size * 0.42, size * 0.82), wing_lo);
        mesh.add_triangle(base2, base2 + 1, base2 + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    // 蝶身纤细高光
    painter.line_segment(
        [rot(0.0, -size * 0.42), rot(0.0, size * 0.46)],
        Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(248, 246, 255, a_edge)),
    );
}

/// 悬浮提示词浮岛用的玄靛琉璃底框。
pub fn floating_dock() -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(20, 21, 46, 224))
        .corner_radius(CornerRadius::same(18))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(212, 206, 255, 92)))
        .inner_margin(egui::Margin::symmetric(14, 10))
        .shadow(egui::epaint::Shadow {
            offset: [0, 14],
            blur: 36,
            spread: 2,
            color: Color32::from_rgba_unmultiplied(6, 7, 22, 195),
        })
}

/// 一团平滑的光：三角扇 + 顶点色插值。
///
/// 为什么不是"叠若干同心圆"：那样每圈都是常量色，边界一定露出色带
/// （2026-11-29 就被这个坑过一次，整屏出现同心环）。
/// 三角扇只有一个圆心顶点 + 一圈边缘顶点，颜色在 GPU 里线性插值，
/// 从中心到边缘 alpha 单调递减，所以它天然是连续的。
///
/// cx/cy 是圆心在 rect 里的相对位置（0..1），r 是半径相对短边的比例。
pub fn paint_glow(painter: &egui::Painter, rect: Rect, cx: f32, cy: f32, r: f32, color: Color32) {
    const SEGMENTS: usize = 48;
    let center = egui::pos2(rect.left() + rect.width() * cx, rect.top() + rect.height() * cy);
    let radius = rect.width().min(rect.height()) * r;
    if radius <= 1.0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let base = mesh.vertices.len() as u32;
    mesh.vertices.push(egui::epaint::Vertex { pos: center, uv: egui::Pos2::ZERO, color });
    let edge = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 0);
    for step in 0..=SEGMENTS {
        let angle = std::f32::consts::TAU * (step as f32 / SEGMENTS as f32);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: center + egui::vec2(angle.cos(), angle.sin()) * radius,
            uv: egui::Pos2::ZERO,
            color: edge,
        });
    }
    for step in 0..SEGMENTS {
        let a = base + 1 + step as u32;
        mesh.indices.extend_from_slice(&[base, a, a + 1]);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// 计算贴合圆角边界内侧 `inset` 的同心内缩矩形与有效圆角半径，
/// 保证顶点与半像素抗锯齿均严格落在外框圆角之内。
fn inset_rounded_rect(rect: Rect, radius: u8, inset: f32) -> (Rect, f32) {
    let safe_inset = inset.max(0.0).min(rect.width() * 0.25).min(rect.height() * 0.25);
    let inner = rect.shrink(safe_inset);
    let r_outer = (radius as f32)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    let r_inner = (r_outer - safe_inset)
        .max(0.0)
        .min(inner.width() * 0.5)
        .min(inner.height() * 0.5);
    (inner, r_inner)
}

/// 点 `p` 到圆角矩形 `(rect, r)` 的精确有符号距离（<= 0 表示在圆角矩形内部或边界上）。
fn rounded_rect_sdf(p: egui::Pos2, rect: Rect, r: f32) -> f32 {
    let r = r.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let half = rect.size() * 0.5;
    let d = (p - rect.center()).abs() - (half - egui::vec2(r, r));
    let outside = egui::vec2(d.x.max(0.0), d.y.max(0.0)).length();
    let inside = d.x.max(d.y).min(0.0);
    outside + inside - r
}

/// 将任意点 `p` 柔和投影/夹紧到圆角矩形 `(rect, r)` 内部（已在内部则原样返回）。
fn clamp_to_rounded_rect(p: egui::Pos2, rect: Rect, r: f32) -> egui::Pos2 {
    let r = r.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let core = Rect::from_min_max(
        egui::pos2(rect.left() + r, rect.top() + r),
        egui::pos2(rect.right() - r, rect.bottom() - r),
    );
    let q = egui::pos2(
        p.x.clamp(core.left(), core.right()),
        p.y.clamp(core.top(), core.bottom()),
    );
    let delta = p - q;
    let dist = delta.length();
    if dist <= r || dist <= 1e-6 {
        p
    } else {
        q + delta * (r / dist)
    }
}

/// 从圆角矩形内部起点 `origin` 沿单位方向 `dir` 发射射线，求穿出边界的精确距离（保证结果点 sdf <= 0）。
fn ray_rounded_rect_exit(origin: egui::Pos2, dir: egui::Vec2, rect: Rect, r: f32) -> f32 {
    let mut t_box = f32::INFINITY;
    if dir.x > 1e-6 {
        t_box = t_box.min((rect.right() - origin.x) / dir.x);
    } else if dir.x < -1e-6 {
        t_box = t_box.min((rect.left() - origin.x) / dir.x);
    }
    if dir.y > 1e-6 {
        t_box = t_box.min((rect.bottom() - origin.y) / dir.y);
    } else if dir.y < -1e-6 {
        t_box = t_box.min((rect.top() - origin.y) / dir.y);
    }
    let t_box = t_box.max(0.0);
    if !t_box.is_finite() || t_box <= 1e-6 {
        return 0.0;
    }
    // 撞在直边上时直接 O(1) 返回；仅当落入四角圆弧外盲区时做 14 步二分（精度 < t_box / 16384）。
    let hit = origin + dir * t_box;
    if rounded_rect_sdf(hit, rect, r) <= 0.0 {
        return t_box;
    }
    let mut lo = 0.0_f32;
    let mut hi = t_box;
    for _ in 0..14 {
        let mid = 0.5 * (lo + hi);
        if rounded_rect_sdf(origin + dir * mid, rect, r) <= 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// 构建严格裁剪在圆角矩形内部的径向光斑 Mesh（鼠标靠角悬停时绝不戳出卡片圆角外）。
fn build_glow_rounded_mesh(
    rect: Rect,
    radius: u8,
    cx: f32,
    cy: f32,
    r: f32,
    color: Color32,
) -> Option<egui::Mesh> {
    if rect.width() <= 2.0 || rect.height() <= 2.0 || color.a() == 0 {
        return None;
    }
    let glow_radius = rect.width().min(rect.height()) * r;
    if glow_radius <= 1.0 {
        return None;
    }
    let (inner, r_inner) = inset_rounded_rect(rect, radius, 0.5);
    let (center_bounds, r_center) = inset_rounded_rect(rect, radius, 0.75);
    let raw_center = egui::pos2(rect.left() + rect.width() * cx, rect.top() + rect.height() * cy);
    let center = clamp_to_rounded_rect(raw_center, center_bounds, r_center);

    const SEGMENTS: usize = 64;
    let mut ring: Vec<(f32, egui::Pos2)> = Vec::with_capacity(SEGMENTS + 64);

    for step in 0..SEGMENTS {
        let angle = std::f32::consts::TAU * (step as f32 / SEGMENTS as f32);
        let dir = egui::vec2(angle.cos(), angle.sin());
        let t_hit = ray_rounded_rect_exit(center, dir, inner, r_inner);
        let t = glow_radius.min(t_hit);
        let p = center + dir * t;
        ring.push(((p.y - center.y).atan2(p.x - center.x), p));
    }

    // 并入落在光斑圆盘内的圆角轮廓点，确保光斑紧贴圆角弧线不缺角
    let outline = rounded_rect_path(inner, r_inner, 48);
    let glow_r2 = glow_radius * glow_radius;
    for &p in outline.iter().take(outline.len().saturating_sub(1)) {
        let d = p - center;
        let len2 = d.length_sq();
        if len2 <= glow_r2 && len2 > 1e-4 {
            ring.push((d.y.atan2(d.x), p));
        }
    }

    ring.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut deduped: Vec<egui::Pos2> = Vec::with_capacity(ring.len());
    for (_, p) in ring {
        if deduped.last().map_or(true, |last| (*last - p).length_sq() > 0.04) {
            deduped.push(p);
        }
    }
    if deduped.len() > 2 {
        if let (Some(first), Some(last)) = (deduped.first(), deduped.last()) {
            if (*first - *last).length_sq() <= 0.04 {
                deduped.pop();
            }
        }
    }
    if deduped.len() < 3 {
        return None;
    }

    // 还原未预乘 RGB，避免边缘衰减二次预乘导致色相发黑
    let base_alpha = color.a() as f32;
    let a_u32 = color.a().max(1) as u32;
    let rgb_r = ((color.r() as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
    let rgb_g = ((color.g() as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
    let rgb_b = ((color.b() as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;

    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, color);
    for &p in &deduped {
        let dist = (p - center).length();
        let falloff = (1.0 - dist / glow_radius).clamp(0.0, 1.0);
        let alpha = (base_alpha * falloff).round().clamp(0.0, 255.0) as u8;
        let col = Color32::from_rgba_unmultiplied(rgb_r, rgb_g, rgb_b, alpha);
        mesh.colored_vertex(p, col);
    }
    let n = deduped.len();
    for i in 0..n {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % n) as u32;
        mesh.add_triangle(0, a, b);
    }
    Some(mesh)
}

/// 圆角安全光斑：与 `paint_glow` 同参，但所有顶点严格受圆角矩形 SDF 夹紧，
/// 专用于圆角玻璃卡片的悬停镜面高光，防止鼠标靠角悬停时戳出卡片外。
pub fn paint_glow_rounded(
    painter: &egui::Painter,
    rect: Rect,
    radius: u8,
    cx: f32,
    cy: f32,
    r: f32,
    color: Color32,
) {
    if let Some(mesh) = build_glow_rounded_mesh(rect, radius, cx, cy, r, color) {
        painter.add(egui::Shape::mesh(mesh));
    }
}

// ───────────────────────── 动效层 ─────────────────────────
//
// 液态玻璃规范里的四件动效（边缘流光 / 弹簧过渡 / 抬起回弹 / 镜面高光跟随指针）
// 在 egui 里都能做，但都不能靠 CSS 那套现成的东西：
//   · 没有 transition-timing-function —— 自己算曲线
//   · 没有 :hover 的合成层 —— 每帧按进度重画
//   · 没有 conic-gradient —— 沿圆角路径采样出一圈线段
// 代价很小：这些都在 CPU 上画几十个顶点，Rust 侧毫无压力。

/// 帧率无关指数阻尼：以衰减率 `speed`（每秒，常用 8..22）将 `current` 平滑逼近 `target`。
///
/// 无论 30fps、60fps 或 144fps，经过相同时间 `T` 后的残余误差恒为 `exp(-speed * T)`，
/// 严格单调无过冲、绝不反抖。
pub fn damp(current: f32, target: f32, speed: f32, dt: f32) -> f32 {
    if speed <= 0.0 || dt <= 0.0 {
        return current;
    }
    let factor = 1.0 - (-speed * dt).exp();
    current + (target - current) * factor
}

/// 三次方缓出曲线（快速启动、柔和收尾），等价 `cubic-bezier(0.33, 1, 0.68, 1)`。
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 三次方对称缓入缓出曲线，适合面板展开、页面过渡等连续动效。
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

/// 弹簧缓动：把线性进度 0..1 映射成带一点过冲的曲线。
///
/// 对应 CSS 的 cubic-bezier(.34,1.56,.64,1) —— 末尾越过 1 再回落。
/// 用阻尼振荡近似：t=0 起于 0，t=1 稳定在 1，中途略冲过。
pub fn spring(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t >= 1.0 {
        return 1.0;
    }
    // 振幅随 t 衰减的余弦振荡：系数是手调的，视觉上接近上面那条贝塞尔
    1.0 - (-6.0 * t).exp() * (7.5 * t).cos()
}

/// 快速启动、缓慢收尾（CSS 的 cubic-bezier(.22,.61,.36,1)）。
pub fn swift(t: f32) -> f32 {
    ease_out_cubic(t)
}

#[derive(Clone, Copy, Debug)]
struct HoverAnimState {
    value: f32,
    velocity: f32,
    last_time: f64,
}

/// 单步推进悬停物理状态：
/// - 入场 (`hovered == true`)：轻阻尼二阶弹簧（ω = 22 rad/s, ζ = 0.78，约 2% 柔和弹性手感）；
/// - 退场 (`hovered == false`)：立即清零速度并走帧率无关指数阻尼，严格单调归零绝不反向抽动；
/// - 返回 `true` 表示仍在运动、需继续请求下一帧重绘，收敛后立即 snap 到 `0.0` 或 `1.0` 省电停绘。
fn step_hover_state(state: &mut HoverAnimState, hovered: bool, dt: f32) -> bool {
    let dt = dt.clamp(0.001, 0.05);
    if hovered {
        let target = 1.0_f32;
        const STIFFNESS: f32 = 484.0;
        const DAMPING: f32 = 34.32;
        let steps = ((dt / 0.008).ceil() as usize).clamp(1, 8);
        let h = dt / steps as f32;
        for _ in 0..steps {
            let accel = (target - state.value) * STIFFNESS - state.velocity * DAMPING;
            state.velocity += accel * h;
            state.value += state.velocity * h;
        }
        state.value = state.value.clamp(0.0, 1.05);
        if (state.value - target).abs() <= 0.002 && state.velocity.abs() <= 0.015 {
            state.value = target;
            state.velocity = 0.0;
            false
        } else {
            true
        }
    } else {
        state.velocity = 0.0;
        state.value = damp(state.value, 0.0, 14.0, dt).max(0.0);
        if state.value <= 0.002 {
            state.value = 0.0;
            false
        } else {
            true
        }
    }
}

/// 取某个控件的悬停进度（约 `0.0..=1.0`）：入场快速柔和带轻微弹性，退场指数阻尼平滑收尾不反抖。
///
/// 收敛后自动 snap 到 `0.0` 或 `1.0` 并停止请求重绘，静止时零 CPU/GPU 额外开销。
pub fn hover_progress(ctx: &egui::Context, id: impl std::hash::Hash, hovered: bool) -> f32 {
    let key = egui::Id::new(("theme_hover_progress", id));
    let (time, dt) = ctx.input(|i| (i.time, i.stable_dt.clamp(0.001, 0.05)));

    let (val, needs_repaint) = ctx.data_mut(|data| {
        let mut state = data.get_temp::<HoverAnimState>(key).unwrap_or(HoverAnimState {
            value: if hovered { 1.0 } else { 0.0 },
            velocity: 0.0,
            last_time: time,
        });
        let elapsed = time - state.last_time;
        let needs_repaint = if elapsed > 0.5 {
            // 控件长期未渲染（例如切页后返回）时直接对齐当前稳态，避免切回页面瞬间残留退场闪动
            state.value = if hovered { 1.0 } else { 0.0 };
            state.velocity = 0.0;
            state.last_time = time;
            false
        } else if elapsed.abs() > 1e-9 {
            state.last_time = time;
            step_hover_state(&mut state, hovered, dt)
        } else {
            let target = if hovered { 1.0 } else { 0.0 };
            (state.value - target).abs() > 0.002 || state.velocity.abs() > 0.015
        };
        data.insert_temp(key, state);
        (state.value, needs_repaint)
    });

    if needs_repaint {
        ctx.request_repaint();
    }
    val
}

/// 沿圆角矩形画一圈"边缘流光"：一条缓慢旋转的锥形亮边。
///
/// 规范里是 conic-gradient + mask 做的（11s 一圈，慢了才有湿润感，快了像加载动画）。
/// egui 没有锥形渐变，就用沿路径采样 + 逐段着色的办法近似 —— 段数够多时看不出接缝。
/// 只给关键卡片用；每张卡都挂一遍会白白多画几百个三角形。
pub fn edge_sheen(painter: &egui::Painter, rect: Rect, radius: u8, angle: f32, strength: f32) {
    if strength <= 0.001 {
        return;
    }
    const SEGMENTS: usize = 96;
    let r = radius as f32;
    let path = rounded_rect_path(rect, r, SEGMENTS);
    let total_edges = path.len().saturating_sub(1).max(1) as f32;
    for (index, pair) in path.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        // 当前段在整圈上的角度，与流光角度求差 -> 亮度按余弦衰减
        let phase = std::f32::consts::TAU * (index as f32 / total_edges);
        let delta = (phase - angle).rem_euclid(std::f32::consts::TAU);
        let behind = (std::f32::consts::TAU - delta).min(delta);
        let glow = (1.0 - behind / 1.1).max(0.0).powi(2);
        if glow <= 0.01 {
            continue;
        }
        let alpha = (glow * 190.0 * strength).clamp(0.0, 255.0) as u8;
        painter.line_segment([a, b], Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(214, 204, 255, alpha)));
    }
}

/// 圆角矩形的周长采样点（顺时针，左上起，精确命中全部 8 个切点并闭合）。
fn rounded_rect_path(rect: Rect, radius: f32, segments: usize) -> Vec<egui::Pos2> {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    if r <= 1e-3 {
        return vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
            rect.left_top(),
        ];
    }
    let per_corner = (segments / 4).max(2);
    let mut points: Vec<egui::Pos2> = Vec::with_capacity(4 * (per_corner + 1) + 1);
    let corners = [
        (egui::pos2(rect.left() + r, rect.top() + r), std::f32::consts::PI),
        (egui::pos2(rect.right() - r, rect.top() + r), std::f32::consts::PI * 1.5),
        (egui::pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (egui::pos2(rect.left() + r, rect.bottom() - r), std::f32::consts::PI * 0.5),
    ];
    for (center, start) in corners {
        for step in 0..=per_corner {
            let angle = start + std::f32::consts::FRAC_PI_2 * (step as f32 / per_corner as f32);
            let p = center + egui::vec2(angle.cos(), angle.sin()) * r;
            if points.last().map_or(true, |last| (*last - p).length_sq() > 1e-6) {
                points.push(p);
            }
        }
    }
    if let Some(first) = points.first().copied() {
        if points.last().map_or(true, |last| (*last - first).length_sq() > 1e-6) {
            points.push(first);
        }
    }
    points
}

/// 构建贴合圆角边界的斜向玻璃柔光 Mesh（中心三角扇，西北亮、东南暗，0px 越过圆角）。
fn build_glass_sheen_mesh(rect: Rect, radius: u8) -> Option<egui::Mesh> {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return None;
    }
    let (inner, r) = inset_rounded_rect(rect, radius, 0.5);
    let path = rounded_rect_path(inner, r, 48);
    let ring_len = path.len().saturating_sub(1);
    if ring_len < 3 {
        return None;
    }
    let w = inner.width().max(1.0);
    let h = inner.height().max(1.0);
    let color_at = |p: egui::Pos2| -> Color32 {
        let nx = ((p.x - inner.left()) / w).clamp(0.0, 1.0);
        let ny = ((p.y - inner.top()) / h).clamp(0.0, 1.0);
        let alpha = (34.0 * (1.0 - nx) * (1.0 - ny)).round().clamp(0.0, 255.0) as u8;
        Color32::from_rgba_unmultiplied(228, 220, 255, alpha)
    };
    let mut mesh = egui::Mesh::default();
    let center = inner.center();
    mesh.colored_vertex(center, color_at(center));
    for &p in &path[..ring_len] {
        mesh.colored_vertex(p, color_at(p));
    }
    for i in 0..ring_len {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % ring_len) as u32;
        mesh.add_triangle(0, a, b);
    }
    Some(mesh)
}

/// 玻璃内部的一层柔光：左上亮、右下暗，读作"这块玻璃有弧度"。
///
/// 沿圆角轮廓内缩 0.5px 构造三角扇在 GPU 内连续插值，既彻底消除百叶窗横纹，
/// 又绝不会在四角戳出圆角外框一像素。
pub fn paint_glass_sheen(painter: &egui::Painter, rect: Rect, radius: u8) {
    if let Some(mesh) = build_glass_sheen_mesh(rect, radius) {
        let clip = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        clip.add(egui::Shape::mesh(mesh));
    }
}

/// 按屏幕位置给玻璃"采光"：把背景光斑在这一点上的颜色取出来，叠进玻璃。
///
/// 为什么不是真模糊：egui 没有离屏后处理，做真 backdrop-filter 要么自建渲染目标、
/// 要么把整窗重绘一遍再采样 —— 代价远大于收益。而"玻璃下面是光"这件事，
/// 只要玻璃染上该处的光色就已经成立：视觉上读到的是同一回事。
/// 这也是规范里"玻璃感靠四样东西撑，不靠真毛玻璃"的同一判断。
pub fn glass_light(screen: Rect, rect: Rect) -> Color32 {
    // 三个光源与 paint_backdrop 里的保持一致（相对整窗的坐标）
    const LIGHTS: [(f32, f32, f32, [f32; 3], f32); 2] = [
        (0.18, 0.04, 0.55, [130.0, 156.0, 255.0], 72.0),
        (0.78, 0.72, 0.44, [170.0, 140.0, 240.0], 56.0),
    ];
    let center = rect.center();
    let nx = ((center.x - screen.left()) / screen.width().max(1.0)).clamp(0.0, 1.0);
    let ny = ((center.y - screen.top()) / screen.height().max(1.0)).clamp(0.0, 1.0);
    let short = screen.width().min(screen.height()).max(1.0);
    let (mut r, mut g, mut b, mut weight) = (0.0f32, 0.0, 0.0, 0.0f32);
    for (lx, ly, lr, color, alpha) in LIGHTS {
        let dx = (nx - lx) * screen.width() / short;
        let dy = (ny - ly) * screen.height() / short;
        let distance = (dx * dx + dy * dy).sqrt();
        // 与 paint_glow 的锥形衰减同形：中心满、边缘 0
        let falloff = (1.0 - distance / lr).max(0.0);
        let glow = falloff * falloff * alpha;
        if glow <= 0.01 {
            continue;
        }
        r += color[0] * glow;
        g += color[1] * glow;
        b += color[2] * glow;
        weight += glow;
    }
    if weight <= 0.01 {
        return Color32::TRANSPARENT;
    }
    // 归一后按 0.55 的比例压进玻璃，避免把玻璃照得过亮而压低文字对比度
    let k = 0.55 / weight;
    Color32::from_rgba_unmultiplied(
        (r * k).min(255.0) as u8,
        (g * k).min(255.0) as u8,
        (b * k).min(255.0) as u8,
        (weight.min(72.0) * 1.5) as u8,
    )
}

/// 页面级的玻璃容器：所有页面分区都用它，别再直接用 egui::Frame::group。
///
/// 用法：`theme::glass_card().show(ui, |ui| { ... })`
/// 它自己会画三层弥散阴影 + 内高光 + 上下边，所以内部的 Frame 只负责排版。
/// 画一段玻璃卡片，**并在画完后补上边缘折射**。
///
/// 这是 `glass_card().show(...)` 的替代品：把返回值接住，拿它的 rect 去画折射。
/// 直接写 `glass_card().show(...)` 的话拿不到 rect（返回值被丢掉了），
/// 那就永远补不上折射 —— 上一版正是这样：原语写好了，一个地方都没用上。
pub fn glass_card_show<R>(
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let inner = glass_card().show(ui, add_contents);
    refract_after(ui, inner.response.rect);
    inner
}

/// 给已经画好的玻璃容器**补一层边缘折射**，并让它在指针靠近时变亮。
///
/// 为什么不在 `glass_card()` 里做：`egui::Frame` 是**声明式**的，
/// 它返回的 fill/stroke/shadow 在构建那一刻就定死了，拿不到「这一刻指针在哪」。
/// 而玻璃的折射强度恰恰由距离决定 —— 光离得近，弯折才明显。
///
/// 用法：
/// ```ignore
/// let inner = theme::glass_card().show(ui, |ui| { ... });
/// theme::refract_after(ui, inner.response.rect);
/// ```
pub fn refract_after(ui: &egui::Ui, rect: Rect) {
    // 指针到矩形边缘的距离，映射到 0..1：越近越亮。
    let hover = ui.ctx().pointer_hover_pos().map_or(0.0, |pointer| {
        let dx = (rect.left() - pointer.x).max(pointer.x - rect.right()).max(0.0);
        let dy = (rect.top() - pointer.y).max(pointer.y - rect.bottom()).max(0.0);
        let distance = (dx * dx + dy * dy).sqrt();
        // 120px 之外不亮，贴边时最亮。
        (1.0 - distance / 120.0).clamp(0.0, 1.0)
    });
    paint_edge_refraction(ui.painter(), rect, RADIUS_CARD, 0.5 + 0.5 * hover);
}

pub fn glass_card() -> egui::Frame {
    egui::Frame::new()
        .fill(GLASS)
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        // 上沿一条亮边是玻璃厚度的主要来源，Frame 的 stroke 只能给一圈，
        // 所以这里给一圈极淡的亮边，内高光交给 Glass::draw 去做。
        .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(236, 232, 255, 64)))
        .inner_margin(egui::Margin::same(16))
        // ★ 阴影用深靛而不是纯黑：深色底上纯黑看不见，等于没有投影。
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 32,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(10, 8, 40, 140),
        })
}

/// 更亮一档的玻璃（放主操作区/预览区），用于需要"浮起来"的容器。
pub fn glass_raised() -> egui::Frame {
    egui::Frame::new()
        .fill(GLASS_HI)
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(240, 236, 255, 92)))
        .inner_margin(egui::Margin::same(16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 12],
            blur: 36,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(10, 8, 40, 165),
        })
}

/// 凹槽（输入区、预览底）：比玻璃更暗，读作"凹进去"。
pub fn glass_sunken() -> egui::Frame {
    egui::Frame::new()
        .fill(GLASS_LO)
        .corner_radius(CornerRadius::same(RADIUS_SMALL))
        .stroke(Stroke::new(1.0_f32, EDGE))
        .inner_margin(egui::Margin::same(12))
}

/// 可复用的玻璃容器 Frame。
pub fn frame(glass: Glass, margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(glass.fill)
        .corner_radius(CornerRadius::same(glass.radius))
        .stroke(Stroke::new(1.0_f32, EDGE))
        .inner_margin(egui::Margin::same(margin))
}

/// Moonlight 选中/未选中状态胶囊按钮（替代旧纯蓝圆角按钮）。
pub fn pill_button(ui: &mut egui::Ui, label: &str, selected: bool, min_size: egui::Vec2) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(text::CAPTION),
        if selected { INK } else { DIM },
    );
    let desired = egui::vec2(
        min_size.x.max(galley.size().x + 22.0),
        min_size.y.max(galley.size().y + 12.0),
    );
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    let hovered = response.hovered();
    let hov = hover_progress(ui.ctx(), ("pill_btn_hover", response.id), hovered).clamp(0.0, 1.0);
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_SMALL);
    let fill = if selected {
        lerp_color(
            Color32::from_rgba_unmultiplied(74, 70, 174, 192),
            Color32::from_rgba_unmultiplied(90, 86, 194, 212),
            hov,
        )
    } else {
        lerp_color_premultiplied(GLASS_LO, GLASS_HI, hov)
    };
    let stroke = if selected {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(212, 206, 255, (156.0 + 32.0 * hov) as u8))
    } else {
        Stroke::new(1.0_f32, EDGE)
    };
    painter.rect_filled(rect, radius, fill);
    if selected {
        paint_top_light(painter, rect, RADIUS_SMALL, 0.30 + 0.12 * hov);
        let r_top = (RADIUS_SMALL as f32).min(rect.width() * 0.5).min(rect.height() * 0.5);
        if rect.width() > r_top * 2.0 + 1.0 {
            painter.line_segment(
                [egui::pos2(rect.left() + r_top, rect.top() + 1.0), egui::pos2(rect.right() - r_top, rect.top() + 1.0)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 64)),
            );
        }
    }
    painter.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
    painter.galley(
        egui::pos2(rect.center().x - galley.size().x * 0.5, rect.center().y - galley.size().y * 0.5),
        galley,
        if selected { INK } else { DIM },
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// 构建严格贴合圆角的平滑水平渐变 Mesh（用于主按钮，零色带台阶且 0px 越过圆角）。
fn build_rounded_horizontal_gradient_mesh(
    rect: Rect,
    radius: u8,
    left_col: Color32,
    right_col: Color32,
) -> Option<egui::Mesh> {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return None;
    }
    let (inner, r) = inset_rounded_rect(rect, radius, 0.25);
    let path = rounded_rect_path(inner, r, 48);
    let ring_len = path.len().saturating_sub(1);
    if ring_len < 3 {
        return None;
    }
    let w = inner.width().max(1.0);
    let color_at = |x: f32| -> Color32 {
        let t = ((x - inner.left()) / w).clamp(0.0, 1.0);
        lerp_color(left_col, right_col, t)
    };
    let mut mesh = egui::Mesh::default();
    let center = inner.center();
    mesh.colored_vertex(center, color_at(center.x));
    for &p in &path[..ring_len] {
        mesh.colored_vertex(p, color_at(p.x));
    }
    for i in 0..ring_len {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % ring_len) as u32;
        mesh.add_triangle(0, a, b);
    }
    Some(mesh)
}

/// Moonlight 全宽/主要渐变行动按钮（ACCENT → VIOLET）。
pub fn primary_button(ui: &mut egui::Ui, label: &str, enabled: bool, size: egui::Vec2) -> egui::Response {
    let sense = if enabled { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let hov = hover_progress(ui.ctx(), ("primary_btn_hover", response.id), hovered).clamp(0.0, 1.0);
    let press = hover_progress(ui.ctx(), ("primary_btn_press", response.id), pressed).clamp(0.0, 1.0);
    let painter = ui.painter();
    let radius = CornerRadius::same(RADIUS_SMALL);
    if enabled {
        // 深邃月光蓝紫渐变（深钴蓝 rgb(66,86,206) → 紫晶 rgb(104,66,198)），确保纯白文字对比度 ≥ 5.1:1
        const PRIMARY_LEFT: Color32 = Color32::from_rgb(66, 86, 206);
        const PRIMARY_RIGHT: Color32 = Color32::from_rgb(104, 66, 198);
        let lift = (14.0 * hov - 8.0 * press).round() as i16;
        let lift_col = |c: Color32| {
            Color32::from_rgb(
                (c.r() as i16 + lift).clamp(0, 255) as u8,
                (c.g() as i16 + lift).clamp(0, 255) as u8,
                (c.b() as i16 + lift).clamp(0, 255) as u8,
            )
        };
        let left_col = lift_col(PRIMARY_LEFT);
        let right_col = lift_col(PRIMARY_RIGHT);
        // 底层用圆角填充兜底，叠加精确贴合圆角的 GPU 线性水平渐变 Mesh 与克制的顶部弧形高光
        painter.rect_filled(rect, radius, lerp_color(left_col, right_col, 0.5));
        if let Some(mesh) = build_rounded_horizontal_gradient_mesh(rect, RADIUS_SMALL, left_col, right_col) {
            painter.add(egui::Shape::mesh(mesh));
        }
        paint_top_light(painter, rect, RADIUS_SMALL, 0.28 + 0.10 * hov);
        let r_top = (RADIUS_SMALL as f32).min(rect.width() * 0.5).min(rect.height() * 0.5);
        if rect.width() > r_top * 2.0 + 1.0 {
            painter.line_segment(
                [egui::pos2(rect.left() + r_top, rect.top() + 1.0), egui::pos2(rect.right() - r_top, rect.top() + 1.0)],
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, (64.0 + 28.0 * hov) as u8)),
            );
        }
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(228, 222, 255, (118.0 + 42.0 * hov) as u8)),
            egui::StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(40, 38, 86, 150));
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    }
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(text::BODY),
        if enabled { Color32::WHITE } else { FAINT },
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}
/// 真毛玻璃底板：把背景图降采样后做多趟盒式模糊，上传成一张纹理。
///
/// 为什么不用 backdrop-filter 那套顾虑：浏览器里的是"每帧重新合成背景层"，
/// 代价是合成层反复重绘；这里模糊只在图片来源变化时算一次，
/// 之后每个面板每帧只是按自己的屏幕位置采样一次纹理 —— 成本与面板数量无关。
pub struct Backdrop {
    /// 模糊底板；没有作品时为空，玻璃退回纯半透明。
    texture: Option<egui::TextureHandle>,
    /// 底板尺寸，用于把屏幕坐标换算成 uv。
    source_size: [usize; 2],
    /// 当前底板来自哪张图，避免同一张图重复模糊。
    tag: String,
}

impl Default for Backdrop {
    fn default() -> Self { Self { texture: None, source_size: [0, 0], tag: String::new() } }
}

impl Backdrop {
    pub fn is_ready(&self) -> bool { self.texture.is_some() }

    /// 从一张已解码的图重建模糊底板。尺寸变化不大时不重建。
    pub fn rebuild(&mut self, ctx: &egui::Context, source: &egui::ColorImage, tag: &str) {
        if self.texture.is_some() && self.source_size == source.size && self.tag_matches(tag) { return; }
        let blurred = blur_color_image(source, 3);
        self.source_size = source.size;
        self.texture = Some(ctx.load_texture(
            format!("studio_backdrop_{tag}"),
            blurred,
            egui::TextureOptions::LINEAR,
        ));
        self.tag = tag.to_owned();
    }

    fn tag_matches(&self, tag: &str) -> bool { self.tag == tag }

    /// 在 rect 范围内画出底板对应的那一块（屏幕空间对齐）。
    pub fn paint(&self, painter: &egui::Painter, rect: Rect, screen: Rect) {
        let Some(texture) = &self.texture else { return };
        let w = screen.width().max(1.0);
        let h = screen.height().max(1.0);
        let image = texture.size_vec2();
        let screen_aspect = w / h;
        let image_aspect = image.x / image.y.max(1.0);
        let (u0, v0, uw, vh) = if image_aspect > screen_aspect {
            let crop = (screen_aspect / image_aspect).clamp(0.0, 1.0);
            ((1.0 - crop) * 0.5, 0.0, crop, 1.0)
        } else {
            let crop = (image_aspect / screen_aspect).clamp(0.0, 1.0);
            (0.0, (1.0 - crop) * 0.5, 1.0, crop)
        };
        let map = |x: f32, y: f32| egui::pos2(
            (u0 + x.clamp(0.0, 1.0) * uw).clamp(0.0, 1.0),
            (v0 + y.clamp(0.0, 1.0) * vh).clamp(0.0, 1.0),
        );
        let uv = Rect::from_min_max(
            map((rect.left() - screen.left()) / w, (rect.top() - screen.top()) / h),
            map((rect.right() - screen.left()) / w, (rect.bottom() - screen.top()) / h),
        );
        painter.image(texture.id(), rect, uv, Color32::WHITE);
    }
}

/// 降采样 + 三趟盒式模糊（近似高斯）。在缩小后的图上做，复杂度可以忽略。
fn blur_color_image(source: &egui::ColorImage, passes: usize) -> egui::ColorImage {
    let (source_w, source_h) = (source.size[0].max(1), source.size[1].max(1));
    let scale = (1.0f32 / 6.0)
        .min(240.0 / source_w as f32)
        .min(240.0 / source_h as f32);
    let target_w = ((source_w as f32 * scale).round() as usize).max(1);
    let target_h = ((source_h as f32 * scale).round() as usize).max(1);
    let mut pixels = vec![egui::Color32::BLACK; target_w * target_h];
    // 区域平均降采样：既缩小又自带一半模糊
    for y in 0..target_h {
        for x in 0..target_w {
            let x0 = x * source_w / target_w;
            let x1 = ((x + 1) * source_w / target_w).max(x0 + 1).min(source_w);
            let y0 = y * source_h / target_h;
            let y1 = ((y + 1) * source_h / target_h).max(y0 + 1).min(source_h);
            let mut r = 0u32; let mut g = 0u32; let mut b = 0u32; let mut a = 0u32; let mut n = 0u32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = source.pixels[sy * source_w + sx];
                    r += p.r() as u32; g += p.g() as u32; b += p.b() as u32; a += p.a() as u32; n += 1;
                }
            }
            let n = n.max(1);
            pixels[y * target_w + x] = Color32::from_rgba_premultiplied((r / n) as u8, (g / n) as u8, (b / n) as u8, (a / n) as u8);
        }
    }
    let mut buffer = pixels;
    for _ in 0..passes {
        buffer = box_blur(&buffer, target_w, target_h);
    }
    egui::ColorImage { size: [target_w, target_h], pixels: buffer }
}

fn box_blur(src: &[Color32], w: usize, h: usize) -> Vec<Color32> {
    let mut out = vec![Color32::BLACK; w * h];
    let channel = |v: u32, n: u32| (v / n.max(1)) as u8;
    for y in 0..h {
        for x in 0..w {
            let mut r = 0u32; let mut g = 0u32; let mut b = 0u32; let mut a = 0u32; let mut n = 0u32;
            for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let nx = (x as i32 + dx).clamp(0, w as i32 - 1) as usize;
                    let ny = (y as i32 + dy).clamp(0, h as i32 - 1) as usize;
                    let p = src[ny * w + nx];
                    r += p.r() as u32; g += p.g() as u32; b += p.b() as u32; a += p.a() as u32; n += 1;
                }
            }
            out[y * w + x] = Color32::from_rgba_premultiplied(channel(r, n), channel(g, n), channel(b, n), channel(a, n));
        }
    }
    out
}
/// 四角星芒（参考图标题后缀的 ✧）。
///
/// 为什么自己画：微软雅黑没有 U+2727，直接写字符会显示成方框。
/// 四个尖角 + 中心一点亮，外加一圈极淡的光晕。
pub fn sparkle(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: Color32) {
    let r = radius.max(1.0);
    let waist = r * 0.28;
    let mut points = Vec::with_capacity(8);
    for step in 0..8 {
        let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_4 * step as f32;
        let length = if step % 2 == 0 { r } else { waist };
        points.push(center + egui::vec2(angle.cos(), angle.sin()) * length);
    }
    painter.circle_filled(center, r * 0.9, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26));
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
    painter.circle_filled(center, r * 0.16, Color32::from_rgba_unmultiplied(255, 255, 255, 220));
}

/// 字级阶梯：从页面标题到辅助说明只有六级，不允许在绘制处随手写 size。
pub mod text {
    pub const DISPLAY: f32 = 26.0;
    pub const TITLE: f32 = 17.0;
    pub const SUBTITLE: f32 = 14.5;
    pub const BODY: f32 = 13.0;
    pub const CAPTION: f32 = 12.0;
    pub const MICRO: f32 = 11.0;
}

/// 间距只用 4 的倍数，避免各处 3/5/7 混用导致"看起来不齐"。
pub mod space {
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 18.0;
    pub const XL: f32 = 26.0;
}

/// 页面级的标题块：主标题 + 一句说明，右侧放操作。
pub fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(egui::RichText::new(title).size(text::DISPLAY).color(INK));
            ui.add_space(space::XS * 0.5);
            ui.label(egui::RichText::new(subtitle).size(text::CAPTION).color(FAINT));
        });
    });
}
/// 手绘几何图标：不用 emoji，也不引入图标字体。
/// 与 `Section::ALL` 全部 11 个工作台严格一一对应，统一线宽与圆角风格：
/// 0=创作首页, 1=作品图库, 2=云端生图, 3=设计画板, 4=导演分镜,
/// 5=视频工坊, 6=编曲工坊, 7=提示词工坊, 8=本地丹房, 9=渠道设置, 10=灵动工坊。
pub fn glyph(painter: &egui::Painter, center: egui::Pos2, kind: u8, color: Color32) {
    let stroke = Stroke::new(1.3_f32, color);
    let r = 5.5;
    match kind {
        // 0 · 创作首页：屋顶折线 + 居所方框 + 小门
        0 => {
            let apex = egui::pos2(center.x, center.y - r);
            let left_eave = egui::pos2(center.x - r, center.y - 0.8);
            let right_eave = egui::pos2(center.x + r, center.y - 0.8);
            painter.line_segment([left_eave, apex], stroke);
            painter.line_segment([apex, right_eave], stroke);
            let body = egui::Rect::from_min_max(
                egui::pos2(center.x - r * 0.72, center.y - 1.2),
                egui::pos2(center.x + r * 0.72, center.y + r * 0.9),
            );
            painter.line_segment([body.left_top(), body.left_bottom()], stroke);
            painter.line_segment([body.right_top(), body.right_bottom()], stroke);
            painter.line_segment([body.left_bottom(), body.right_bottom()], stroke);
            painter.line_segment(
                [egui::pos2(center.x, body.bottom()), egui::pos2(center.x, center.y + 1.8)],
                stroke,
            );
        }
        // 1 · 作品图库：两张错位叠放的照片框
        1 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center + egui::vec2(-1.6, -1.6), egui::vec2(r * 1.55, r * 1.35)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(center + egui::vec2(1.8, 1.8), egui::vec2(r * 1.55, r * 1.35)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        // 2 · 云端生图：画框中升起的四芒星光点
        2 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(r * 2.0, r * 1.7)),
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(center + egui::vec2(-2.2, -1.4), 1.5, color);
            painter.line_segment(
                [egui::pos2(center.x - r * 0.65, center.y + r * 0.45), egui::pos2(center.x + 0.5, center.y - 0.6)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(center.x + 0.5, center.y - 0.6), egui::pos2(center.x + r * 0.65, center.y + r * 0.45)],
                stroke,
            );
        }
        // 3 · 设计画板：四宫格排版画板块
        3 => {
            let gap = 1.2;
            let cell = r * 0.82;
            let rects = [
                egui::Rect::from_min_size(egui::pos2(center.x - cell - gap * 0.5, center.y - cell - gap * 0.5), egui::vec2(cell, cell * 1.2)),
                egui::Rect::from_min_size(egui::pos2(center.x + gap * 0.5, center.y - cell - gap * 0.5), egui::vec2(cell, cell * 0.75)),
                egui::Rect::from_min_size(egui::pos2(center.x - cell - gap * 0.5, center.y + gap * 0.7), egui::vec2(cell, cell * 0.75)),
                egui::Rect::from_min_size(egui::pos2(center.x + gap * 0.5, center.y - cell * 0.15), egui::vec2(cell, cell * 1.15)),
            ];
            for rect in rects {
                painter.rect_stroke(rect, egui::CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            }
        }
        // 4 · 导演分镜：场记板（顶部斜纹打板条 + 镜框）
        4 => {
            let box_rect = egui::Rect::from_center_size(center, egui::vec2(r * 2.0, r * 1.7));
            painter.rect_stroke(box_rect, egui::CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            let bar_y = box_rect.top() + 3.4;
            painter.line_segment([egui::pos2(box_rect.left(), bar_y), egui::pos2(box_rect.right(), bar_y)], stroke);
            painter.line_segment([egui::pos2(center.x - 2.6, box_rect.top()), egui::pos2(center.x - 1.0, bar_y)], stroke);
            painter.line_segment([egui::pos2(center.x + 1.4, box_rect.top()), egui::pos2(center.x + 3.0, bar_y)], stroke);
        }
        // 5 · 视频工坊：胶片框 + 中央播放三角
        5 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(r * 2.05, r * 1.55)),
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            let tri = vec![
                egui::pos2(center.x - 2.0, center.y - 2.6),
                egui::pos2(center.x + 3.0, center.y),
                egui::pos2(center.x - 2.0, center.y + 2.6),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
        // 6 · 编曲工坊：双八分音符（连梁 + 双符干 + 双实心符头）
        6 => {
            let left_head = egui::pos2(center.x - 3.0, center.y + 3.2);
            let right_head = egui::pos2(center.x + 2.6, center.y + 2.0);
            let left_top = egui::pos2(left_head.x + 1.4, center.y - 3.6);
            let right_top = egui::pos2(right_head.x + 1.4, center.y - 4.8);
            painter.line_segment([egui::pos2(left_head.x + 1.4, left_head.y), left_top], stroke);
            painter.line_segment([egui::pos2(right_head.x + 1.4, right_head.y), right_top], stroke);
            painter.line_segment([left_top, right_top], Stroke::new(1.8_f32, color));
            painter.circle_filled(left_head, 2.0, color);
            painter.circle_filled(right_head, 2.0, color);
        }
        // 7 · 提示词工坊：三条长短不一的文本行 + 右下角星点
        7 => {
            for (index, width) in [1.85f32, 1.45, 0.95].iter().enumerate() {
                let y = center.y - r * 0.65 + index as f32 * 4.2;
                painter.line_segment(
                    [egui::pos2(center.x - r, y), egui::pos2(center.x - r + r * width, y)],
                    stroke,
                );
            }
            painter.circle_filled(egui::pos2(center.x + r * 0.65, center.y + r * 0.55), 1.6, color);
        }
        // 8 · 本地丹房：丹炉圆环 + 中心炽点 + 顶部炉耳
        8 => {
            painter.circle_stroke(center + egui::vec2(0.0, 0.8), r * 0.82, stroke);
            painter.circle_filled(center + egui::vec2(0.0, 0.8), 2.0, color);
            painter.line_segment(
                [egui::pos2(center.x - 2.6, center.y - r * 0.92), egui::pos2(center.x + 2.6, center.y - r * 0.92)],
                stroke,
            );
        }
        // 9 · 渠道设置：双轨滑块
        9 => {
            painter.line_segment([egui::pos2(center.x - r, center.y - 3.0), egui::pos2(center.x + r, center.y - 3.0)], stroke);
            painter.circle_filled(egui::pos2(center.x + 2.0, center.y - 3.0), 2.2, color);
            painter.line_segment([egui::pos2(center.x - r, center.y + 3.5), egui::pos2(center.x + r, center.y + 3.5)], stroke);
            painter.circle_filled(egui::pos2(center.x - 3.0, center.y + 3.5), 2.2, color);
        }
        // 10 · 灵动工坊：对称几何月光蝴蝶 / 灵动菱翼
        _ => {
            let body_top = egui::pos2(center.x, center.y - r * 0.56);
            let body_mid = egui::pos2(center.x, center.y + 0.5);
            let body_bot = egui::pos2(center.x, center.y + r * 0.68);
            painter.line_segment([body_top, body_bot], stroke);
            for side in [-1.0_f32, 1.0_f32] {
                let upper_tip = egui::pos2(center.x + side * r * 1.02, center.y - r * 0.78);
                let upper_outer = egui::pos2(center.x + side * r * 0.84, center.y + 0.55);
                let lower_tip = egui::pos2(center.x + side * r * 0.54, center.y + r * 0.92);
                painter.line_segment([egui::pos2(center.x, center.y - 0.8), upper_tip], stroke);
                painter.line_segment([upper_tip, upper_outer], stroke);
                painter.line_segment([upper_outer, body_mid], stroke);
                painter.line_segment([upper_outer, lower_tip], stroke);
                painter.line_segment([lower_tip, body_bot], stroke);
                painter.circle_filled(egui::pos2(center.x + side * 1.7, center.y - r * 0.94), 0.95, color);
            }
            painter.circle_filled(egui::pos2(center.x, center.y - 0.35), 1.35, color);
        }
    }
}

/// 一颗五角星（收藏角标）。用内接于半径 r 的十个顶点连线，不用图片资源。
pub fn star(painter: &egui::Painter, center: egui::Pos2, r: f32, color: Color32) {
    let mut points = Vec::with_capacity(10);
    for index in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * index as f32 / 10.0;
        let radius = if index % 2 == 0 { r } else { r * 0.44 };
        points.push(center + egui::vec2(angle.cos(), angle.sin()) * radius);
    }
    let mut mesh = egui::Mesh::default();
    if let Some(first) = points.first().copied() {
        mesh.colored_vertex(first, color);
        for point in points.iter().skip(1) {
            mesh.colored_vertex(*point, color);
        }
        for index in 1..9u32 {
            mesh.add_triangle(0, index, index + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// 分类色：与 `Section::ALL` 全部 11 个入口一一对应，低饱和月光宝石色系只做识别用。
pub const ENTRY_TINTS: [Color32; 11] = [
    Color32::from_rgb(168, 186, 255), // 0 创作首页
    Color32::from_rgb(238, 176, 196), // 1 作品图库
    Color32::from_rgb(112, 174, 248), // 2 云端生图
    Color32::from_rgb(120, 212, 186), // 3 设计画板
    Color32::from_rgb(240, 186, 122), // 4 导演分镜
    Color32::from_rgb(192, 152, 242), // 5 视频工坊
    Color32::from_rgb(126, 206, 236), // 6 编曲工坊
    Color32::from_rgb(144, 212, 156), // 7 提示词工坊
    Color32::from_rgb(236, 152, 128), // 8 本地丹房
    Color32::from_rgb(164, 180, 212), // 9 渠道设置
    Color32::from_rgb(132, 224, 214), // 10 灵动工坊（月光浅碧）
];

/// 一张入口卡：图标 + 标题 + 说明 + 分类色点，悬停时整卡抬升。
/// 从顶边往下衰减的一层白光 —— 玻璃「上亮下暗」的那一半。
///
/// 用一条竖渐变画在圆角矩形的上半部分：顶部 alpha 最高，到 60% 高度处归零。
/// 不做成整块渐变是刻意的：整块会让卡片下半发灰，反而脏。
/// 把一张纹理画进**圆角**矩形里。
///
/// 为什么不能直接 `painter.image`：它是直角矩形，会把外框的圆角盖掉 ——
/// 缩略图四角变成尖的，而周围卡片都是圆的，一眼就看出来不协调。
///
/// 做法：先用 `with_clip_rect` 限定在矩形内画图，再在四个角补四块圆角遮罩
/// （用外框同色盖住）。这是「画完再盖」而不是真裁剪，但对不透明的玻璃底色
/// 完全等效，而且不用手写三角剖分。
pub fn paint_rounded_image(
    painter: &egui::Painter,
    texture: egui::TextureId,
    rect: egui::Rect,
    uv: egui::Rect,
    radius: u8,
    backdrop: Color32,
) {
    let clipped = painter.with_clip_rect(rect);
    clipped.image(texture, rect, uv, Color32::WHITE);
    if radius > 0 {
        let r = (radius as f32).min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
        // ★ 遮罩必须是**不透明**的：`backdrop` 若是半透明色，盖在图片上只会把它染色，
        //   四角依旧是尖的（第一版就是这么失败的，截图里完全看不出变化）。
        //   GLASS_LO 是 premultiplied(15,16,18,150)，把它还原成不透明大约是 (26,28,31)。
        let opaque_mask = Color32::from_rgb(
            ((backdrop.r() as u32 * 255 / backdrop.a().max(1) as u32).min(255)) as u8,
            ((backdrop.g() as u32 * 255 / backdrop.a().max(1) as u32).min(255)) as u8,
            ((backdrop.b() as u32 * 255 / backdrop.a().max(1) as u32).min(255)) as u8,
        );
        // ★ 遮罩要盖住的是「方角减去四分之一圆」那一块 —— 即**圆弧外侧**。
        //   做法：以**角点**为扇形原点，沿圆弧撒点，三角形扇正好填满角上那块多余的区域。
        //   第一版以圆弧圆心为原点，画出来的是四分之一圆**内部**，方向反了。
        const SEGMENTS: usize = 8;
        for (corner, signs) in [
            (rect.left_top(), (-1.0f32, -1.0f32)),
            (rect.right_top(), (1.0, -1.0)),
            (rect.left_bottom(), (-1.0, 1.0)),
            (rect.right_bottom(), (1.0, 1.0)),
        ] {
            // 圆弧圆心：角点往矩形内部退 r。
            let center = egui::pos2(corner.x - signs.0 * r, corner.y - signs.1 * r);
            let mut mesh = egui::Mesh::default();
            // 顶点 0 = 角点本身。
            mesh.colored_vertex(corner, opaque_mask);
            for step in 0..=SEGMENTS {
                let angle = std::f32::consts::FRAC_PI_2 * (step as f32 / SEGMENTS as f32);
                // 从角点出发、朝矩形内部的那段圆弧。
                let point = egui::pos2(
                    center.x + signs.0 * r * angle.cos(),
                    center.y + signs.1 * r * angle.sin(),
                );
                mesh.colored_vertex(point, opaque_mask);
            }
            for step in 0..SEGMENTS {
                mesh.add_triangle(0, step as u32 + 1, step as u32 + 2);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
    }
}

/// 指针在某个矩形内的归一化位置，返回 -1..1（中心为 0，边缘为 ±1）。
///
/// 用于视差：鼠标往右上，就返回 (+1, -1) 这样。
/// 指针不在窗口里时返回 (0,0) —— 图像回到正中，静止时不该有任何偏移。
pub fn pointer_parallax(ctx: &egui::Context, rect: egui::Rect) -> (f32, f32) {
    let Some(pointer) = ctx.pointer_hover_pos() else {
        return (0.0, 0.0);
    };
    let x = ((pointer.x - rect.center().x) / (rect.width() * 0.5).max(1.0)).clamp(-1.0, 1.0);
    let y = ((pointer.y - rect.center().y) / (rect.height() * 0.5).max(1.0)).clamp(-1.0, 1.0);
    (x, y)
}

/// 把纹理画进矩形，并按视差做**轻微位移**。
///
/// 为什么要偏移 UV 而不是位移矩形：位移矩形会在边上露出底色；
/// 而「保持矩形不动、只挪 UV 取样窗口」看起来就是「镜头在动、画框没动」，
/// 正是视差想要的那种景深感。
///
/// `strength` 是最大偏移量（占图像宽/高的比例）。0.03 大约是 3%，
/// 再多就会让人觉得图在飘。
/// 把一个**实心矩形**画成任意四边形（四点透视）。
///
/// 这是 egui 里做「3D 倾斜」的唯一办法：`rect_filled` 只能画轴对齐矩形，
/// 而 Mesh 的顶点可以任意摆放 —— 四个角一挪，就成了斜切的平面。
///
/// 参数是四个角的最终位置，顺序：左上、右上、左下、右下。
pub fn paint_quad(painter: &egui::Painter, corners: [egui::Pos2; 4], color: Color32) {
    let mut mesh = egui::Mesh::default();
    for corner in corners {
        mesh.colored_vertex(corner, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
}

/// 同上，但把一张纹理贴到四边形上（UV 固定为整张图）。
pub fn paint_quad_textured(
    painter: &egui::Painter,
    texture: egui::TextureId,
    corners: [egui::Pos2; 4],
    uv: egui::Rect,
    tint: Color32,
) {
    let mut mesh = egui::Mesh::default();
    // 顶点顺序必须与 corners 一致：左上、右上、左下、右下。
    let uvs = [
        egui::pos2(uv.left(), uv.top()),
        egui::pos2(uv.right(), uv.top()),
        egui::pos2(uv.left(), uv.bottom()),
        egui::pos2(uv.right(), uv.bottom()),
    ];
    for (corner, uv_point) in corners.iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *corner,
            uv: uv_point,
            color: tint,
        });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh.texture_id = texture;
    painter.add(egui::Shape::mesh(mesh));
}

/// 按「绕 Y 轴（左右转）与 X 轴（上下俯仰）各转一点点」算出四个角的新位置。
///
/// 不做真正的 3D 变换矩阵：卡片是平面，只要让**近侧边变长、远侧边变短**，
/// 人眼就会读出「它转向我了」。这是透视投影最省的一阶近似。
///
/// `tilt_x` / `tilt_y` 取 -1..1（指针位置），`depth` 是最大收缩比例。
pub fn card_corners(rect: egui::Rect, tilt_x: f32, tilt_y: f32, depth: f32) -> [egui::Pos2; 4] {
    let half_w = rect.width() * 0.5;
    let half_h = rect.height() * 0.5;
    // 指针在右侧 → 右边是近侧（变高），左边是远侧（变矮）。
    let left_scale = 1.0 + (-tilt_x) * depth;
    let right_scale = 1.0 + tilt_x * depth;
    // 指针在上方 → 上边是近侧（变宽），下边变窄。
    let top_scale = 1.0 + (-tilt_y) * depth;
    let bottom_scale = 1.0 + tilt_y * depth;
    let center = rect.center();
    [
        // 左上：受 left 与 top 两侧共同影响，取两者的平均收缩。
        egui::pos2(
            center.x - half_w * (left_scale + top_scale) * 0.5,
            center.y - half_h * (left_scale + top_scale) * 0.5,
        ),
        egui::pos2(
            center.x + half_w * (right_scale + top_scale) * 0.5,
            center.y - half_h * (right_scale + top_scale) * 0.5,
        ),
        egui::pos2(
            center.x - half_w * (left_scale + bottom_scale) * 0.5,
            center.y + half_h * (left_scale + bottom_scale) * 0.5,
        ),
        egui::pos2(
            center.x + half_w * (right_scale + bottom_scale) * 0.5,
            center.y + half_h * (right_scale + bottom_scale) * 0.5,
        ),
    ]
}

pub fn paint_parallax_image(
    painter: &egui::Painter,
    texture: egui::TextureId,
    rect: egui::Rect,
    base_uv: egui::Rect,
    (px, py): (f32, f32),
    strength: f32,
) {
    paint_dolly_image(painter, texture, rect, base_uv, (px, py), strength, 0.0);
}

/// 视差 + 变焦：`zoom` 是推拉幅度（0 = 不变焦）。
///
/// 两者叠加比单用视差更像「镜头」：指针偏离中心时，取景既**平移**又**微微推近**，
/// 人眼把这种组合读成「相机在动」，而文字不动就自然成了前景。
pub fn paint_dolly_image(
    painter: &egui::Painter,
    texture: egui::TextureId,
    rect: egui::Rect,
    base_uv: egui::Rect,
    (px, py): (f32, f32),
    strength: f32,
    zoom: f32,
) {
    // UV 窗口按相反方向挪：鼠标往右上，取景往左下，视觉上是「镜头跟着移」。
    // 变焦：离中心越远，取样窗口越小（= 推近）。
    let distance = (px * px + py * py).sqrt().min(1.0);
    let shrink = 1.0 - zoom * distance;
    let width = base_uv.width() * shrink;
    let height = base_uv.height() * shrink;
    let shift_x = -px * strength * width;
    let shift_y = -py * strength * height;
    // 夹在 0..1 内，绝不把 UV 推到图外（那会采到边缘拉伸的像素）。
    // 变焦后窗口以原中心为基准收缩。
    let center_u = base_uv.center().x + shift_x;
    let center_v = base_uv.center().y + shift_y;
    let left = (center_u - width * 0.5).clamp(0.0, (1.0 - width).max(0.0));
    let top = (center_v - height * 0.5).clamp(0.0, (1.0 - height).max(0.0));
    let shifted = egui::Rect::from_min_size(egui::pos2(left, top), egui::vec2(width, height));
    painter.with_clip_rect(rect).image(texture, rect, shifted, Color32::WHITE);
}

/// 构建真正贴合圆角边界的顶部弧形玻璃漫反射高光 Mesh：
/// - 整体同心内缩 0.5px，左上、右上分别按有效圆角半径做 10 段四分之一圆弧采样；
/// - 底部自然衰减到 `alpha = 0`，若卡片较扁高光延及下圆角，同样沿下圆角收拢避让；
/// - 相邻扫描行构成左右对称水平梯形带，GPU 光栅化无横纹且 0px 越过圆角边界。
fn build_top_light_mesh(rect: egui::Rect, radius: u8, strength: f32) -> Option<egui::Mesh> {
    if rect.width() <= 2.0 || rect.height() <= 2.0 {
        return None;
    }
    let (inner, r) = inset_rounded_rect(rect, radius, 0.5);
    let band = (rect.height() * 0.55).min(inner.height());
    if band <= 1.0 {
        return None;
    }
    let top_alpha = (18.0 * strength).clamp(0.0, 255.0);
    if top_alpha < 1.0 {
        return None;
    }

    let top = inner.top();
    let bottom = (top + band).min(inner.bottom());
    let actual_band = (bottom - top).max(1.0);
    const ARC_STEPS: usize = 10;

    // 给定高度 y ∈ [inner.top(), inner.bottom()]，解析计算圆角矩形精确水平缩进 dx(y)
    let inset_x_at = |y: f32| -> f32 {
        if r <= 0.0 {
            return 0.0;
        }
        let top_arc_end = inner.top() + r;
        let bot_arc_start = inner.bottom() - r;
        if y < top_arc_end {
            let dy = (top_arc_end - y).clamp(0.0, r);
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else if y > bot_arc_start {
            let dy = (y - bot_arc_start).clamp(0.0, r);
            r - (r * r - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        }
    };

    let mut ys: Vec<f32> = Vec::with_capacity(ARC_STEPS * 2 + 4);
    let mut push_y = |y: f32| {
        let y = y.clamp(top, bottom);
        if ys.last().map_or(true, |last| y - *last > 1e-4) {
            ys.push(y);
        }
    };

    if r > 1e-3 {
        // 上圆角区：按等角度采样 10 段，精确贴合左右上四分之一圆弧
        for step in 0..=ARC_STEPS {
            let theta = std::f32::consts::FRAC_PI_2 * (step as f32 / ARC_STEPS as f32);
            let y = (top + r) - r * theta.cos();
            if y >= bottom {
                break;
            }
            push_y(y);
        }
        // 下圆角避让：当卡片极扁导致 band 进入下圆角区时，同样按弧线向内收拢
        let bot_arc_start = inner.bottom() - r;
        if bottom > bot_arc_start {
            push_y(bot_arc_start);
            for step in 1..=ARC_STEPS {
                let theta = std::f32::consts::FRAC_PI_2 * (step as f32 / ARC_STEPS as f32);
                let y = bot_arc_start + r * theta.sin();
                if y >= bottom {
                    break;
                }
                push_y(y);
            }
        }
    } else {
        push_y(top);
    }
    push_y(bottom);

    if ys.len() < 2 {
        return None;
    }

    let mut mesh = egui::Mesh::default();
    for &y in &ys {
        let dx = inset_x_at(y).min(inner.width() * 0.5);
        let xl = inner.left() + dx;
        let xr = inner.right() - dx;
        let t = ((y - top) / actual_band).clamp(0.0, 1.0);
        let alpha = (top_alpha * (1.0 - t)).round().clamp(0.0, 255.0) as u8;
        let color = Color32::from_rgba_unmultiplied(255, 255, 255, alpha);
        mesh.colored_vertex(egui::pos2(xl, y), color);
        mesh.colored_vertex(egui::pos2(xr, y), color);
    }
    for row in 0..(ys.len() - 1) {
        let a = (row * 2) as u32;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        mesh.add_triangle(a, b, d);
        mesh.add_triangle(a, d, c);
    }
    Some(mesh)
}

pub fn paint_top_light(painter: &egui::Painter, rect: egui::Rect, radius: u8, strength: f32) {
    if let Some(mesh) = build_top_light_mesh(rect, radius, strength) {
        painter.add(egui::Shape::mesh(mesh));
    }
}

/// 玻璃的**边缘折射**：内侧一圈比外沿更亮的窄带。
///
/// 真实玻璃的边缘会把背后的光弯折进来，表现为「外沿暗、内侧亮」的一条细带。
/// 少了它，圆角矩形看起来只是「一块半透明颜色」，加上之后才会读成「一片玻璃」。
///
/// 做法：用四条内缩 1px 的细矩形画最外圈，再往里一层减弱 —— 比画一整圈描边更像折射，
/// 因为折射是**渐变**，不是一条硬线。
pub fn paint_edge_refraction(painter: &egui::Painter, rect: Rect, radius: u8, strength: f32) {
    let alpha = (strength * 26.0).clamp(0.0, 255.0);
    if alpha < 1.0 {
        return;
    }
    // 外沿：稍亮
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, alpha as u8)),
        egui::StrokeKind::Inside,
    );
    // 内侧再收 1px，减半 —— 形成两档，读起来是渐变而不是硬边。
    painter.rect_stroke(
        rect.shrink(1.0),
        CornerRadius::same(radius.saturating_sub(1)),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, (alpha * 0.45) as u8)),
        egui::StrokeKind::Inside,
    );
}

/// 悬停抬升：返回该用的阴影，调用方直接喂给 `epaint::Shadow`。
///
/// ★ 为什么抬升只改阴影、不改位置：卡片一动，里面的**文字会跟着抖**，
///   而文字抖动会让整块界面显得廉价。阴影加深已经足够传达「浮起来了」。
pub fn hover_shadow(hover: f32) -> egui::epaint::Shadow {
    let h = hover.clamp(0.0, 1.0);
    egui::epaint::Shadow {
        offset: [0, (10.0 + 6.0 * h) as i8],
        blur: (32.0 + 16.0 * h) as u8,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(4, 9, 22, (150.0 + 55.0 * h) as u8),
    }
}

pub fn entry_card(ui: &mut egui::Ui, index: usize, title: &str, subtitle: &str) -> egui::Response {
    entry_card_sized(ui, index, egui::vec2(210.0, 112.0), title, subtitle)
}

pub fn entry_card_sized(ui: &mut egui::Ui, index: usize, card_size: egui::Vec2, title: &str, subtitle: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(card_size, egui::Sense::click());
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();
    // 物理阻尼进度：悬停入场带极轻弹性，退场指数阻尼平滑收尾绝不反抖
    let hover = hover_progress(ui.ctx(), ("entry_card", index), hovered);
    let press = hover_progress(ui.ctx(), ("entry_press", index), pressed);
    let hover_clamped = hover.clamp(0.0, 1.0);
    // 抬起 translateY(-2px) + scale(1.012)，按下回弹 scale(.994)
    let lift = -2.0 * hover;
    let scale = 1.0 + 0.012 * hover - 0.006 * press;
    let body = Rect::from_center_size(
        rect.center() + egui::vec2(0.0, lift),
        rect.size() * scale,
    );
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(RADIUS_CARD);
    // 深靛弥散投影随悬停加深（规范：抬起时阴影要跟着变，否则像贴纸）
    for (spread, base) in [(7.0f32, 30u8), (3.0, 34), (1.0, 40)] {
        let alpha = (base as f32 * (0.55 + 0.45 * hover_clamped)).clamp(0.0, 255.0) as u8;
        painter.rect_filled(
            body.expand(spread),
            egui::CornerRadius::same((RADIUS_CARD as f32 + spread) as u8),
            Color32::from_rgba_unmultiplied(8, 6, 30, alpha),
        );
    }
    // ★ 深色半透明月光衬底（静息→悬停平滑提亮），在首页明亮人物/月亮高光背景上依然保证文字高对比度
    let card_fill = lerp_color(
        Color32::from_rgba_unmultiplied(24, 23, 58, 182),
        Color32::from_rgba_unmultiplied(38, 36, 84, 210),
        hover_clamped,
    );
    painter.rect_filled(body, radius, card_fill);
    // 贴合圆角的克制顶部弧形漫反射高光（0px 越出圆角顶角，且不压淡白字）
    paint_top_light(painter, body, RADIUS_CARD, 0.34 + 0.16 * hover_clamped);
    // 描边分两层：外面一层珠光切边，里面一层玻璃边缘折射。
    painter.rect_stroke(body, radius, Stroke::new(1.0_f32, EDGE), egui::StrokeKind::Inside);
    // 边缘折射：玻璃的「厚度」来自这一圈，而不是描边本身。
    // 悬停时折射线更强 —— 光弯得更厉害，说明它离你更近。
    paint_edge_refraction(painter, body, RADIUS_CARD, 0.55 + 0.45 * hover_clamped);
    // 镜面高光跟随指针（规范第 4 件）：严格裁剪在圆角卡片内部，靠角悬停不溢出
    if hover_clamped > 0.03 {
        if let Some(pointer) = ui.ctx().pointer_hover_pos() {
            let rel = egui::pos2(
                ((pointer.x - body.left()) / body.width().max(1.0)).clamp(0.0, 1.0),
                ((pointer.y - body.top()) / body.height().max(1.0)).clamp(0.0, 1.0),
            );
            paint_glow_rounded(
                painter,
                body,
                RADIUS_CARD,
                rel.x,
                rel.y,
                0.85,
                Color32::from_rgba_unmultiplied(150, 195, 255, (32.0 * hover_clamped) as u8),
            );
        }
        // 边缘流光：11 秒一圈，只在悬停时可见（常驻会像加载动画），内缩 0.7px 匹配 1.4px 线宽避免外溢
        let angle = (ui.ctx().input(|i| i.time) as f32 * 0.571).rem_euclid(std::f32::consts::TAU);
        let sheen_rect = body.shrink(0.7);
        edge_sheen(painter, sheen_rect, RADIUS_CARD, angle, hover_clamped * 0.85);
    }
    // 顶部水平高光线严格藏在左右圆角切点之间
    let r_edge = (RADIUS_CARD as f32).min(body.width() * 0.5).min(body.height() * 0.5);
    if body.width() > r_edge * 2.0 + 1.0 {
        painter.line_segment(
            [egui::pos2(body.left() + r_edge, body.top() + 1.0), egui::pos2(body.right() - r_edge, body.top() + 1.0)],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, (26.0 + 30.0 * hover_clamped) as u8)),
        );
    }
    let tint = ENTRY_TINTS[index.min(ENTRY_TINTS.len() - 1)];
    // 分类色左侧 3px 竖条：y 范围严格收在圆角高度以内（>= radius.max(14)），x 内缩 1px 不压坏左描边
    let bar_inset_y = (RADIUS_CARD as f32).max(14.0).min(body.height() * 0.45);
    let bar_h = (body.height() - bar_inset_y * 2.0).max(0.0);
    if bar_h > 1.0 {
        painter.rect_filled(
            egui::Rect::from_min_size(body.left_top() + egui::vec2(1.0, bar_inset_y), egui::vec2(3.0, bar_h)),
            egui::CornerRadius::same(2),
            tint,
        );
    }
    // 图标与两行文字作为一个整体在卡片里垂直居中；窄卡（如 6 列 Quick Links）自动紧凑字号与左边距，避免五字标题贴边。
    let compact = body.width() < 138.0;
    let title_height = if compact { 13.0 } else { text::SUBTITLE };
    let subtitle_height = text::MICRO;
    let gap_between = if compact { 4.0 } else { 5.0 };
    let block_height = title_height + gap_between + subtitle_height;
    let block_top = body.center().y - block_height * 0.5;
    let glyph_x = if compact { 20.0 } else { 26.0 };
    let text_x = if compact { 35.0 } else { 46.0 };
    let glyph_center = egui::pos2(body.left() + glyph_x, body.center().y);
    glyph(painter, glyph_center, index as u8, tint);
    let text_clip = painter.with_clip_rect(body.shrink2(egui::vec2(6.0, 4.0)));
    text_clip.text(
        egui::pos2(body.left() + text_x, block_top),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(title_height),
        INK,
    );
    text_clip.text(
        egui::pos2(body.left() + text_x, block_top + title_height + gap_between),
        egui::Align2::LEFT_TOP,
        subtitle,
        egui::FontId::proportional(subtitle_height),
        FAINT,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}


#[cfg(test)]
mod tilt_tests {
    use super::*;
    use egui::{pos2, Rect, Vec2};

    fn rect() -> Rect {
        Rect::from_min_size(pos2(100.0, 50.0), Vec2::new(200.0, 160.0))
    }

    #[test]
    fn with_no_tilt_the_corners_are_the_original_rectangle() {
        // ★ 这条最重要：静止状态下卡片**必须一点都不能歪**。
        //   倾斜只在指针靠近时出现；常驻歪着会让整屏图看起来是斜的。
        let q = card_corners(rect(), 0.0, 0.0, 0.10);
        assert!((q[0].x - rect().left()).abs() < 0.01);
        assert!((q[0].y - rect().top()).abs() < 0.01);
        assert!((q[3].x - rect().right()).abs() < 0.01);
        assert!((q[3].y - rect().bottom()).abs() < 0.01);
    }

    #[test]
    fn tilting_keeps_the_far_side_shorter_than_the_near_side() {
        // 透视的判据：近侧边比远侧边长。倾斜错了会变成「纸片翻折」，比不做还难看。
        let q = card_corners(rect(), 1.0, 0.0, 0.10);
        let left_h = (q[2].y - q[0].y).abs();
        let right_h = (q[3].y - q[1].y).abs();
        assert!((left_h - right_h).abs() > 1.0, "两侧高度应当不等: {left_h} vs {right_h}");
    }

    #[test]
    fn tilt_direction_follows_the_pointer_side() {
        // 指针在右半边 → 右边靠近 → 右边更高。反过来就是「跟你反着转」。
        let right = card_corners(rect(), 1.0, 0.0, 0.10);
        let right_side = (right[3].y - right[1].y).abs();
        let left_side = (right[2].y - right[0].y).abs();
        assert!(right_side > left_side, "指针在右，右边应当更高（更近）");

        let left = card_corners(rect(), -1.0, 0.0, 0.10);
        let left_side = (left[2].y - left[0].y).abs();
        let right_side2 = (left[3].y - left[1].y).abs();
        assert!(left_side > right_side2, "指针在左，左边应当更高（更近）");
    }

    #[test]
    fn tilt_stays_subtle_at_the_configured_depth() {
        // depth=0.10 时最极端也只缩 10% —— 超过就是翻折感，不是卡片了。
        let q = card_corners(rect(), 1.0, 1.0, 0.10);
        let max_inset = 40.0; // 远大于 10% 的任何合理表现都算失败
        assert!(q[0].x <= rect().left() + max_inset);
        assert!(q[0].y <= rect().top() + max_inset);
    }

    fn assert_mesh_strictly_inside_rounded_rect(mesh: &egui::Mesh, rect: Rect, radius: u8, label: &str) {
        let r = (radius as f32).min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
        assert!(!mesh.vertices.is_empty(), "{label}: mesh 不应为空");
        assert!(!mesh.indices.is_empty(), "{label}: mesh 索引不应为空");
        for (idx, v) in mesh.vertices.iter().enumerate() {
            let p = v.pos;
            assert!(
                p.x >= rect.left() - 0.01 && p.x <= rect.right() + 0.01 && p.y >= rect.top() - 0.01 && p.y <= rect.bottom() + 0.01,
                "{label}: 顶点 #{idx} ({p:?}) 超出矩形包围盒 {rect:?}"
            );
            let sdf = rounded_rect_sdf(p, rect, r);
            assert!(
                sdf <= 0.01,
                "{label}: 顶点 #{idx} ({p:?}) 越出圆角边界 (r={r}, sdf={sdf})"
            );
            // 显式检查四角区域：凡是落入圆角外方框的顶点，到圆角圆心的距离必须 <= r + 0.01，
            // 确保四角圆弧外的三角形盲区绝对没有顶点。
            let corners = [
                (p.x < rect.left() + r && p.y < rect.top() + r, pos2(rect.left() + r, rect.top() + r), "左上角"),
                (p.x > rect.right() - r && p.y < rect.top() + r, pos2(rect.right() - r, rect.top() + r), "右上角"),
                (p.x > rect.right() - r && p.y > rect.bottom() - r, pos2(rect.right() - r, rect.bottom() - r), "右下角"),
                (p.x < rect.left() + r && p.y > rect.bottom() - r, pos2(rect.left() + r, rect.bottom() - r), "左下角"),
            ];
            for (in_corner_box, center, name) in corners {
                if in_corner_box {
                    let dist = (p - center).length();
                    assert!(
                        dist <= r + 0.01,
                        "{label}: 顶点 #{idx} ({p:?}) 落入{name}圆弧外三角形盲区 (dist={dist}, r={r})"
                    );
                }
            }
        }
    }

    #[test]
    fn top_light_vertices_stay_strictly_inside_rounded_corners() {
        let cases = [
            ("quick_link_card", Rect::from_min_size(pos2(24.0, 40.0), Vec2::new(120.0, 94.0)), RADIUS_CARD),
            ("standard_entry_card", Rect::from_min_size(pos2(10.0, 10.0), Vec2::new(210.0, 112.0)), RADIUS_CARD),
            ("flat_capsule_card", Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(140.0, 28.0)), RADIUS_CARD),
            ("panel_card", Rect::from_min_size(pos2(50.0, 80.0), Vec2::new(240.0, 120.0)), RADIUS_PANEL),
        ];
        for (name, card, radius) in cases {
            let mesh = build_top_light_mesh(card, radius, 1.0).expect("应生成顶部高光 Mesh");
            assert_mesh_strictly_inside_rounded_rect(&mesh, card, radius, name);
            // 顶部应亮、底部应完全衰减为 0 且沿 y 单调非增
            let top_alpha = mesh.vertices.first().unwrap().color.a();
            let bottom_alpha = mesh.vertices.last().unwrap().color.a();
            assert!(top_alpha > 0, "{name}: 顶部 alpha 应大于 0");
            assert_eq!(bottom_alpha, 0, "{name}: 底部 alpha 应收敛到 0");
            for pair in mesh.vertices.chunks_exact(2) {
                assert_eq!(pair[0].color.a(), pair[1].color.a(), "{name}: 同一水平扫描行左右 alpha 应对称一致");
            }
        }
    }

    #[test]
    fn glass_sheen_rounded_glow_and_primary_gradient_stay_inside_rounded_corners() {
        let card = Rect::from_min_size(pos2(30.0, 60.0), Vec2::new(132.0, 94.0));
        let sheen = build_glass_sheen_mesh(card, RADIUS_CARD).expect("应生成圆角玻璃柔光 Mesh");
        assert_mesh_strictly_inside_rounded_rect(&sheen, card, RADIUS_CARD, "paint_glass_sheen");

        let btn_grad = build_rounded_horizontal_gradient_mesh(card, RADIUS_SMALL, ACCENT, VIOLET)
            .expect("应生成圆角水平渐变 Mesh");
        assert_mesh_strictly_inside_rounded_rect(&btn_grad, card, RADIUS_SMALL, "primary_button_gradient");

        // 鼠标在四个极端角落和中心悬停时，圆角安全光斑顶点都必须严格留在圆角卡片内部
        let glow_color = Color32::from_rgba_unmultiplied(150, 195, 255, 32);
        for (name, cx, cy) in [
            ("glow_top_left", 0.0, 0.0),
            ("glow_top_right", 1.0, 0.0),
            ("glow_bottom_left", 0.0, 1.0),
            ("glow_bottom_right", 1.0, 1.0),
            ("glow_center", 0.5, 0.5),
        ] {
            let mesh = build_glow_rounded_mesh(card, RADIUS_CARD, cx, cy, 0.85, glow_color)
                .expect("应生成圆角安全光斑 Mesh");
            assert_mesh_strictly_inside_rounded_rect(&mesh, card, RADIUS_CARD, name);
        }
    }

    #[test]
    fn damp_is_monotonic_and_framerate_independent() {
        // 1) 上升与下降均严格单调且绝不越过目标值
        let mut up = 0.0_f32;
        for _ in 0..40 {
            let next = damp(up, 1.0, 14.0, 1.0 / 60.0);
            assert!(next >= up && next <= 1.0, "上升阻尼应单调且不过冲: prev={up}, next={next}");
            up = next;
        }
        assert!(up > 0.99, "经过 40 帧后应逼近 1.0，实际 {up}");

        let mut down = 1.0_f32;
        for _ in 0..40 {
            let next = damp(down, 0.0, 14.0, 1.0 / 60.0);
            assert!(next <= down && next >= 0.0, "下降阻尼应单调且不下冲: prev={down}, next={next}");
            down = next;
        }
        assert!(down < 0.01, "经过 40 帧后应逼近 0.0，实际 {down}");

        // 2) 帧率无关性：总时长 0.12s 下不同步长拆分的结果应当一致
        let speed = 12.0;
        let single = damp(0.15, 0.95, speed, 0.12);
        let mut six_steps = 0.15_f32;
        for _ in 0..6 {
            six_steps = damp(six_steps, 0.95, speed, 0.02);
        }
        let mut twenty_four_steps = 0.15_f32;
        for _ in 0..24 {
            twenty_four_steps = damp(twenty_four_steps, 0.95, speed, 0.005);
        }
        assert!((single - six_steps).abs() < 1e-5, "single={single} vs six={six_steps}");
        assert!((single - twenty_four_steps).abs() < 1e-5, "single={single} vs 24={twenty_four_steps}");
    }

    #[test]
    fn hover_state_exits_monotonically_without_rebound_and_snaps_to_rest() {
        let mut state = HoverAnimState { value: 0.0, velocity: 0.0, last_time: 0.0 };
        let dt = 1.0 / 60.0;
        let mut peak = 0.0_f32;
        let mut settled_in = false;
        for _ in 0..90 {
            let repaint = step_hover_state(&mut state, true, dt);
            peak = peak.max(state.value);
            if !repaint {
                settled_in = true;
                break;
            }
        }
        assert!(settled_in, "入场动画应在 1.5s 内收敛停绘");
        assert_eq!(state.value, 1.0, "入场收敛后应精确 snap 到 1.0");
        assert!(peak >= 1.0 && peak <= 1.05, "入场轻弹性峰值应克制在 1.0..=1.05，实际 {peak}");

        // 稳态退场：每帧严格单调递减，绝不反向抽动，且最终 snap 到 0.0 停绘
        let mut prev = state.value;
        let mut settled_out = false;
        for _ in 0..90 {
            let repaint = step_hover_state(&mut state, false, dt);
            assert!(state.value <= prev && state.value >= 0.0, "退场不可反抖: prev={prev}, curr={}", state.value);
            prev = state.value;
            if !repaint {
                settled_out = true;
                break;
            }
        }
        assert!(settled_out, "退场动画应在 1.5s 内收敛停绘");
        assert_eq!(state.value, 0.0, "退场收敛后应精确 snap 到 0.0");

        // 中途打断退场（高正向速度时突然移出）：同样立刻单调衰减，无反抖
        let mut mid = HoverAnimState { value: 0.0, velocity: 0.0, last_time: 0.0 };
        for _ in 0..5 {
            step_hover_state(&mut mid, true, dt);
        }
        assert!(mid.value > 0.1 && mid.velocity > 0.0);
        let mut prev_mid = mid.value;
        for _ in 0..90 {
            let repaint = step_hover_state(&mut mid, false, dt);
            assert!(mid.value <= prev_mid && mid.value >= 0.0, "中途退场不可反抖: prev={prev_mid}, curr={}", mid.value);
            prev_mid = mid.value;
            if !repaint {
                break;
            }
        }
        assert_eq!(mid.value, 0.0);
    }

    #[test]
    fn easing_curves_hit_endpoints_and_stay_smooth() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);

        assert_eq!(ease_in_out_cubic(0.0), 0.0);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(ease_in_out_cubic(1.0), 1.0);

        let mut prev_out = 0.0_f32;
        let mut prev_io = 0.0_f32;
        for i in 1..=20 {
            let t = i as f32 / 20.0;
            let o = ease_out_cubic(t);
            let io = ease_in_out_cubic(t);
            assert!(o >= prev_out && o <= 1.0);
            assert!(io >= prev_io && io <= 1.0);
            prev_out = o;
            prev_io = io;
        }
    }
}
