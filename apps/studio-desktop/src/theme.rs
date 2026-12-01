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
pub const INK: Color32 = Color32::from_rgb(240, 237, 237);
pub const DIM: Color32 = Color32::from_rgb(196, 201, 209);
pub const FAINT: Color32 = Color32::from_rgb(152, 160, 172);

/// 语义色
pub const OK: Color32 = Color32::from_rgb(52, 211, 153);
pub const WARN: Color32 = Color32::from_rgb(251, 191, 36);
pub const ERR: Color32 = Color32::from_rgb(248, 113, 113);
pub const PENDING: Color32 = Color32::from_rgb(88, 146, 245);
/// 丹房的主色：hsl(217 89% 61%)
pub const ACCENT: Color32 = Color32::from_rgb(63, 130, 240);

/// 玻璃填充。规范要求半透明，且在白玻璃上"想浮起来"要加深色低透明度；
/// 这里是深玻璃，同理反向处理：想浮起来就加浅色低透明度。
// 玻璃底＝丹房 panel 的 hsl(235 6.8% 13.5%) 取半透明，冷而不发蓝紫
// ★ 这里必须传"已乘 alpha"的值：from_rgba_premultiplied 是 const，from_rgba_unmultiplied 不是。
// 注释里同时写出对应的未乘颜色，方便以后改。
// ★ alpha 是关键：原来 @205 几乎是实心深灰板，背后的光一点透不出来，
// 于是整屏看着平平的、发闷。液态玻璃要"透"，深色档的经验区间是 150–175。
pub const GLASS: Color32 = Color32::from_rgba_premultiplied(23, 23, 27, 155);     // (37,38,44) @155
pub const GLASS_HI: Color32 = Color32::from_rgba_premultiplied(35, 36, 41, 170);  // (52,54,62) @170
pub const GLASS_LO: Color32 = Color32::from_rgba_premultiplied(15, 16, 18, 150);  // (26,27,31) @150
/// 描边只取 11% —— 丹房的 border-l2 就是 color-mix(currentColor 11%)
pub const EDGE: Color32 = Color32::from_rgba_premultiplied(18, 19, 20, 30);    // (150,158,172) @30
/// 顶部内高光：玻璃的"厚度"来自这一条 1px 亮线
pub const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(34, 34, 34, 34);  // 白 @34

pub const RADIUS_CARD: u8 = 18;
pub const RADIUS_PANEL: u8 = 22;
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
                Color32::from_rgba_unmultiplied(4, 6, 11, alpha),
            );
        }
        painter.rect_filled(rect, radius, self.fill);
        // 边缘描边：外侧一圈极淡的暗边，压住玻璃与背景的交界
        painter.rect_stroke(rect, radius, Stroke::new(1.0, EDGE), egui::StrokeKind::Inside);
        // ① 顶部内高光 —— 整块玻璃最亮的一条，厚度全靠它
        //    用圆角矩形的上半段描边模拟内高光，比直线段更贴合圆角
        let hi = 1.0;
        painter.line_segment(
            [egui::pos2(rect.left() + self.radius as f32, rect.top() + hi),
             egui::pos2(rect.right() - self.radius as f32, rect.top() + hi)],
            Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 46)),
        );
        // ② 左右厚度：极淡的竖向亮线，只在上下各留出圆角
        for x in [rect.left() + hi, rect.right() - hi] {
            painter.line_segment(
                [egui::pos2(x, rect.top() + self.radius as f32),
                 egui::pos2(x, rect.bottom() - self.radius as f32)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 16)),
            );
        }
        // ③ 底部暗线：玻璃下沿的收口，没有它玻璃会像贴纸
        painter.line_segment(
            [egui::pos2(rect.left() + self.radius as f32, rect.bottom() - hi),
             egui::pos2(rect.right() - self.radius as f32, rect.bottom() - hi)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 62)),
        );
    }
}

/// 背景：竖向渐变 + 两团大光斑。
/// 玻璃没有底可透就会变成一块脏灰，这一层是整套观感的地基。
pub fn paint_backdrop(painter: &egui::Painter, rect: Rect, time: f64, motion: bool, hero: Option<&egui::TextureHandle>) {
    // 中性深灰蓝：取自丹房深色 panel 的 hsl(235 6.8% 13.5%)，上下只差一点点明度
    let top = Color32::from_rgb(15, 16, 20);
    let bottom = Color32::from_rgb(22, 23, 28);
    let mut mesh = egui::Mesh::default();
    let idx = mesh.vertices.len() as u32;
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_top(), uv: egui::Pos2::ZERO, color: top });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_top(), uv: egui::Pos2::ZERO, color: top });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_bottom(), uv: egui::Pos2::ZERO, color: bottom });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_bottom(), uv: egui::Pos2::ZERO, color: bottom });
    mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx, idx + 2, idx + 3]);
    painter.add(egui::Shape::mesh(mesh));

    // ★ 光斑：玻璃要"透"就必须有明暗落差可透。
    // 以前叠实心同心圆会出硬边色带 —— 那是因为每圈是常量色。
    // 这里改用"三角扇 + 顶点色插值"：圆心亮、边缘透明，一次成型，天然平滑无带。
    let _ = (time, motion);
    // 强度是调过的：30/22 在深底上几乎看不见，玻璃于是没有东西可透。
    // 这里给到 82/58，并把半径放大，让整屏有"从左上打过来的光"的读感。
    // 只留两团，且都不贴角：贴角的圆在矩形外被裁掉一半，会在角落堆成一片刺眼的色块
    // （2026-11-30 截图里左下那块紫就是它）。半径也收一档，让光"扫过来"而不是"糊一片"。
    paint_glow(painter, rect, 0.18, 0.04, 0.55, Color32::from_rgba_unmultiplied(88, 132, 222, 66));
    paint_glow(painter, rect, 0.78, 0.72, 0.44, Color32::from_rgba_unmultiplied(104, 92, 186, 40));
    // 有最近作品时，把它铺成整窗背景并压暗到只作"底"，玻璃才有东西可透。
    if let Some(texture) = hero {
        let image = texture.size_vec2();
        let target_aspect = rect.width() / rect.height().max(1.0);
        let image_aspect = image.x / image.y.max(1.0);
        let uv = if image_aspect > target_aspect {
            let crop = target_aspect / image_aspect;
            Rect::from_min_max(egui::pos2((1.0 - crop) * 0.5, 0.0), egui::pos2((1.0 + crop) * 0.5, 1.0))
        } else {
            let crop = image_aspect / target_aspect;
            Rect::from_min_max(egui::pos2(0.0, (1.0 - crop) * 0.5), egui::pos2(1.0, (1.0 + crop) * 0.5))
        };
        painter.image(texture.id(), rect, uv, Color32::from_rgba_unmultiplied(255, 255, 255, 255));
        // 压暗：让前景文字始终可读（对比度是底线，不是装饰）
        painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(9, 12, 20, 205));
    }

}

/// 一团平滑的光：三角扇 + 顶点色插值。
///
/// 为什么不是"叠若干同心圆"：那样每圈都是常量色，边界一定露出色带
/// （2026-11-29 就被这个坑过一次，整屏出现同心环）。
/// 三角扇只有一个圆心顶点 + 一圈边缘顶点，颜色在 GPU 里线性插值，
/// 从中心到边缘 alpha 单调递减，所以它天然是连续的。
///
/// cx/cy 是圆心在 rect 里的相对位置（0..1），r 是半径相对短边的比例。
fn paint_glow(painter: &egui::Painter, rect: Rect, cx: f32, cy: f32, r: f32, color: Color32) {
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

// ───────────────────────── 动效层 ─────────────────────────
//
// 液态玻璃规范里的四件动效（边缘流光 / 弹簧过渡 / 抬起回弹 / 镜面高光跟随指针）
// 在 egui 里都能做，但都不能靠 CSS 那套现成的东西：
//   · 没有 transition-timing-function —— 自己算曲线
//   · 没有 :hover 的合成层 —— 每帧按进度重画
//   · 没有 conic-gradient —— 沿圆角路径采样出一圈线段
// 代价很小：这些都在 CPU 上画几十个顶点，Rust 侧毫无压力。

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
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 取某个控件的悬停进度（0..1），带弹簧缓动。
///
/// egui 的 animate_bool 负责推进时间，这里只负责把线性值套成弹簧。
pub fn hover_progress(ctx: &egui::Context, id: impl std::hash::Hash, hovered: bool) -> f32 {
    spring(ctx.animate_bool_with_time(egui::Id::new(id), hovered, 0.22))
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
    for (index, pair) in path.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        // 当前段在整圈上的角度，与流光角度求差 -> 亮度按余弦衰减
        let phase = std::f32::consts::TAU * (index as f32 / SEGMENTS as f32);
        let delta = (phase - angle).rem_euclid(std::f32::consts::TAU);
        let behind = (std::f32::consts::TAU - delta).min(delta);
        let glow = (1.0 - behind / 1.1).max(0.0).powi(2);
        if glow <= 0.01 {
            continue;
        }
        let alpha = (glow * 190.0 * strength) as u8;
        painter.line_segment([a, b], Stroke::new(1.4, Color32::from_rgba_unmultiplied(190, 220, 255, alpha)));
    }
}

/// 圆角矩形的周长采样点（顺时针，左上起）。
fn rounded_rect_path(rect: Rect, radius: f32, segments: usize) -> Vec<egui::Pos2> {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let mut points = Vec::with_capacity(segments + 1);
    let corners = [
        (egui::pos2(rect.left() + r, rect.top() + r), std::f32::consts::PI),
        (egui::pos2(rect.right() - r, rect.top() + r), std::f32::consts::PI * 1.5),
        (egui::pos2(rect.right() - r, rect.bottom() - r), 0.0),
        (egui::pos2(rect.left() + r, rect.bottom() - r), std::f32::consts::PI * 0.5),
    ];
    let per_corner = segments / 4;
    for (center, start) in corners {
        for step in 0..per_corner {
            let angle = start + std::f32::consts::FRAC_PI_2 * (step as f32 / per_corner as f32);
            points.push(center + egui::vec2(angle.cos(), angle.sin()) * r);
        }
    }
    if let Some(first) = points.first().copied() {
        points.push(first);
    }
    points
}

/// 玻璃内部的一层柔光：左上亮、右下暗，读作"这块玻璃有弧度"。
///
/// 用一列竖向渐变的窄条拼出斜向明暗：egui 没有线性渐变，
/// 但把几十条 alpha 递变的窄条并排画出来，视觉上就是平滑的斜向光。
pub fn paint_glass_sheen(painter: &egui::Painter, rect: Rect, radius: u8) {
    let _ = radius;
    // ★ 不能用"并排若干窄条"来拼渐变：条与条之间是硬边界，
    // 40 条排下来就是一层百叶窗（2026-11-30 截图上那排横纹）。
    // 改成三个顶点做一次线性插值，颜色在 GPU 里连续过渡。
    let mut mesh = egui::Mesh::default();
    let bright = Color32::from_rgba_unmultiplied(176, 206, 255, 30);
    let clear = Color32::from_rgba_unmultiplied(176, 206, 255, 0);
    mesh.colored_vertex(egui::pos2(rect.left(), rect.top()), bright);
    mesh.colored_vertex(egui::pos2(rect.right(), rect.top()), clear);
    mesh.colored_vertex(egui::pos2(rect.right(), rect.bottom()), clear);
    mesh.colored_vertex(egui::pos2(rect.left(), rect.bottom()), bright);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    let clip = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    clip.add(egui::Shape::mesh(mesh));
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
        (0.18, 0.04, 0.55, [88.0, 132.0, 222.0], 66.0),
        (0.78, 0.72, 0.44, [104.0, 92.0, 186.0], 40.0),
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
        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 18)))
        .inner_margin(egui::Margin::same(16))
        // ★ 阴影用带蓝的黑，而不是纯黑：深色底上纯黑看不见，等于没有投影。
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 32,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(4, 9, 22, 150),
        })
}

/// 更亮一档的玻璃（放主操作区/预览区），用于需要"浮起来"的容器。
pub fn glass_raised() -> egui::Frame {
    egui::Frame::new()
        .fill(GLASS_HI)
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 34)))
        .inner_margin(egui::Margin::same(16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 12],
            blur: 36,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(4, 9, 22, 175),
        })
}

/// 凹槽（输入区、预览底）：比玻璃更暗，读作"凹进去"。
pub fn glass_sunken() -> egui::Frame {
    egui::Frame::new()
        .fill(GLASS_LO)
        .corner_radius(CornerRadius::same(RADIUS_SMALL))
        .stroke(Stroke::new(1.0, EDGE))
        .inner_margin(egui::Margin::same(12))
}

/// 可复用的玻璃容器 Frame。
pub fn frame(glass: Glass, margin: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(glass.fill)
        .corner_radius(CornerRadius::same(glass.radius))
        .stroke(Stroke::new(1.0, EDGE))
        .inner_margin(egui::Margin::same(margin))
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
/// 每个图元都用同一套线宽与圆角，保证放在一起是一组。
pub fn glyph(painter: &egui::Painter, center: egui::Pos2, kind: u8, color: Color32) {
    let stroke = Stroke::new(1.3, color);
    let r = 5.5;
    match kind {
        // 云端生图：一个方框里升起的光点
        0 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(r * 2.0, r * 1.7)),
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(center + egui::vec2(0.0, -1.0), 2.0, color);
        }
        // 提示词工坊：三条长短不一的横线
        1 => {
            for (index, width) in [1.8f32, 1.4, 1.0].iter().enumerate() {
                let y = center.y - r * 0.6 + index as f32 * 5.0;
                painter.line_segment(
                    [egui::pos2(center.x - r, y), egui::pos2(center.x - r + r * 2.0 * width, y)],
                    stroke,
                );
            }
        }
        // 本地丹房：炉膛（圆 + 中心点）
        2 => {
            painter.circle_stroke(center, r * 0.9, stroke);
            painter.circle_filled(center, 2.2, color);
        }
        // 视频剪辑：胶片两孔
        3 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center, egui::vec2(r * 2.0, r * 1.4)),
                egui::CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [egui::pos2(center.x - r * 0.5, center.y - r * 0.4), egui::pos2(center.x - r * 0.5, center.y + r * 0.4)],
                stroke,
            );
            painter.line_segment(
                [egui::pos2(center.x + r * 0.5, center.y - r * 0.4), egui::pos2(center.x + r * 0.5, center.y + r * 0.4)],
                stroke,
            );
        }
        // 作品图库：两张叠起来的照片（后一张错位，读作"多张"）
        5 => {
            painter.rect_stroke(
                egui::Rect::from_center_size(center + egui::vec2(-1.5, -1.5), egui::vec2(r * 1.6, r * 1.4)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                egui::Rect::from_center_size(center + egui::vec2(1.8, 1.8), egui::vec2(r * 1.6, r * 1.4)),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        // 渠道设置：滑块
        _ => {
            painter.line_segment([egui::pos2(center.x - r, center.y - 3.0), egui::pos2(center.x + r, center.y - 3.0)], stroke);
            painter.circle_filled(egui::pos2(center.x + 2.0, center.y - 3.0), 2.2, color);
            painter.line_segment([egui::pos2(center.x - r, center.y + 3.5), egui::pos2(center.x + r, center.y + 3.5)], stroke);
            painter.circle_filled(egui::pos2(center.x - 3.0, center.y + 3.5), 2.2, color);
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

/// 分类色：每个入口一个低饱和色，只做识别用，不做装饰。
pub const ENTRY_TINTS: [Color32; 6] = [
    Color32::from_rgb(96, 156, 240),
    Color32::from_rgb(126, 200, 168),
    Color32::from_rgb(226, 168, 108),
    Color32::from_rgb(180, 150, 228),
    Color32::from_rgb(150, 168, 196),
    Color32::from_rgb(238, 176, 196),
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
        let r = radius as f32;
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

pub fn paint_top_light(painter: &egui::Painter, rect: egui::Rect, _radius: u8, strength: f32) {
    let band = rect.height() * 0.55;
    if band <= 1.0 {
        return;
    }
    let top_alpha = (18.0 * strength).clamp(0.0, 255.0) as f32;
    if top_alpha < 1.0 {
        return;
    }
    // ★ 用 Mesh 做**真正的顶点渐变**，而不是分段近似。
    //
    //   第一版是 24 条横线叠出来的，结果在深色背景上能看到一道道横纹（截图里很明显），
    //   比不做还难看。原因是每一段是常量色，段与段之间的跳变肉眼可见。
    //   Mesh 把颜色放在**顶点**上，由光栅化逐像素插值，中间没有任何台阶。
    let mut mesh = egui::Mesh::default();
    let bright = Color32::from_rgba_unmultiplied(255, 255, 255, top_alpha as u8);
    let clear = Color32::from_rgba_unmultiplied(255, 255, 255, 0);
    let top = rect.top();
    let bottom = (rect.top() + band).min(rect.bottom());
    // 四个顶点：左上亮、右上亮、左下透、右下透。
    mesh.colored_vertex(egui::pos2(rect.left(), top), bright);
    mesh.colored_vertex(egui::pos2(rect.right(), top), bright);
    mesh.colored_vertex(egui::pos2(rect.left(), bottom), clear);
    mesh.colored_vertex(egui::pos2(rect.right(), bottom), clear);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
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
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, alpha as u8)),
        egui::StrokeKind::Inside,
    );
    // 内侧再收 1px，减半 —— 形成两档，读起来是渐变而不是硬边。
    painter.rect_stroke(
        rect.shrink(1.0),
        CornerRadius::same(radius.saturating_sub(1)),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (alpha * 0.45) as u8)),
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
    let (rect, response) = ui.allocate_exact_size(egui::vec2(210.0, 112.0), egui::Sense::click());
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();
    // 弹簧进度：悬停抬升与按下回弹都走同一条曲线，才有"有重量"的手感
    let hover = hover_progress(ui.ctx(), ("entry_card", index), hovered);
    let press = hover_progress(ui.ctx(), ("entry_press", index), pressed);
    // 抬起 translateY(-2px) + scale(1.012)，按下回弹 scale(.992)
    let lift = -2.0 * hover;
    let scale = 1.0 + 0.012 * hover - 0.006 * press;
    let body = Rect::from_center_size(
        rect.center() + egui::vec2(0.0, lift),
        rect.size() * scale,
    );
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(RADIUS_CARD);
    // 投影随悬停加深（规范：抬起时阴影要跟着变，否则像贴纸）
    for (spread, base) in [(7.0f32, 30u8), (3.0, 34), (1.0, 40)] {
        let alpha = (base as f32 * (0.55 + 0.45 * hover)) as u8;
        painter.rect_filled(
            body.expand(spread),
            egui::CornerRadius::same((RADIUS_CARD as f32 + spread) as u8),
            Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
        );
    }
    // ★ 静息态也要有层次。
    //
    //   原来这里是一块 `GLASS` 纯色填充 —— 而 GLASS 与背景几乎同色，于是每张卡
    //   看上去都像贴着背景的一张纸。悬停时的高光/流光很好看，但用户不悬停时
    //   看到的就是「平的」。
    //
    //   玻璃最基本的特征是**上亮下暗**：光线从上方来，靠近顶边的那一小段更亮。
    //   用两层叠出来：底色 + 一层从上到下衰减的白。这一层不加任何悬停条件。
    painter.rect_filled(body, radius, if hover > 0.35 { GLASS_HI } else { GLASS });
    paint_top_light(painter, body, RADIUS_CARD, 1.0);
    // 描边分两层：外面一层暗（把卡片从背景里「切」出来），里面一层亮（玻璃边缘受光）。
    painter.rect_stroke(body, radius, Stroke::new(1.0, EDGE), egui::StrokeKind::Inside);
    // 边缘折射：玻璃的「厚度」来自这一圈，而不是描边本身。
    // 悬停时折射线更强 —— 光弯得更厉害，说明它离你更近。
    paint_edge_refraction(painter, body, RADIUS_CARD, 0.55 + 0.45 * hover);
    // 镜面高光跟随指针（规范第 4 件）：只给当前悬停的这张卡画
    if hover > 0.05 {
        if let Some(pointer) = ui.ctx().pointer_hover_pos() {
            let rel = egui::pos2(
                ((pointer.x - body.left()) / body.width()).clamp(0.0, 1.0),
                ((pointer.y - body.top()) / body.height()).clamp(0.0, 1.0),
            );
            paint_glow(painter, body, rel.x, rel.y, 0.85, Color32::from_rgba_unmultiplied(150, 195, 255, (30.0 * hover) as u8));
        }
        // 边缘流光：11 秒一圈，只在悬停时可见（常驻会像加载动画）
        let angle = (ui.ctx().input(|i| i.time) as f32 * 0.571).rem_euclid(std::f32::consts::TAU);
        edge_sheen(painter, body, RADIUS_CARD, angle, hover * 0.85);
    }
    painter.line_segment(
        [egui::pos2(body.left() + 16.0, body.top() + 1.0), egui::pos2(body.right() - 16.0, body.top() + 1.0)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (26.0 + 30.0 * hover) as u8)),
    );
    let tint = ENTRY_TINTS[index.min(ENTRY_TINTS.len() - 1)];
    // 分类色用左侧 3px 竖条表达，比只染图标更明确，也不喧哗。
    painter.rect_filled(
        egui::Rect::from_min_size(body.left_top() + egui::vec2(0.0, 14.0), egui::vec2(3.0, body.height() - 28.0)),
        egui::CornerRadius::same(2),
        tint,
    );
    // 图标与两行文字作为一个整体在卡片里垂直居中。
    // 原来用固定 top 偏移（34 / 27 / 50），卡片一变高内容就全挤在上半部分。
    let title_height = text::SUBTITLE;
    let subtitle_height = text::MICRO;
    let gap_between = 5.0;
    let block_height = title_height + gap_between + subtitle_height;
    let block_top = body.center().y - block_height * 0.5;
    let glyph_center = egui::pos2(body.left() + 26.0, body.center().y);
    glyph(painter, glyph_center, index as u8, tint);
    painter.text(
        egui::pos2(body.left() + 46.0, block_top),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(title_height),
        INK,
    );
    painter.text(
        egui::pos2(body.left() + 46.0, block_top + title_height + gap_between),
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
}
