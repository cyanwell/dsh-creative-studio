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
pub const GLASS: Color32 = Color32::from_rgba_premultiplied(30, 31, 36, 205);     // (37,38,44) @205
pub const GLASS_HI: Color32 = Color32::from_rgba_premultiplied(42, 44, 50, 216);  // (50,52,59) @216
pub const GLASS_LO: Color32 = Color32::from_rgba_premultiplied(20, 21, 24, 185);  // (28,29,33) @185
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
        // 外投影：大、散、低透明度 —— 规范里"大而散的外投影"是玻璃厚度的第三个来源
        if self.glow {
            for step in 0..3 {
                let spread = 6.0 + step as f32 * 5.0;
                let alpha = 26u8.saturating_sub(step as u8 * 7);
                painter.rect_filled(
                    rect.expand(spread),
                    CornerRadius::same(self.radius.saturating_add(spread as u8)),
                    Color32::from_rgba_unmultiplied(6, 10, 18, alpha),
                );
            }
        }
        painter.rect_filled(rect, radius, self.fill);
        painter.rect_stroke(rect, radius, Stroke::new(1.0, EDGE), egui::StrokeKind::Inside);
        // 上高光 + 下暗边 = 玻璃的"厚度"。只画上半段，整圈画会变成描边。
        painter.line_segment(
            [egui::pos2(rect.left() + 16.0, rect.top() + 1.0), egui::pos2(rect.right() - 16.0, rect.top() + 1.0)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
        );
        painter.line_segment(
            [egui::pos2(rect.left() + 16.0, rect.bottom() - 1.0), egui::pos2(rect.right() - 16.0, rect.bottom() - 1.0)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 40)),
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

    // 刻意不画光斑：同心圆叠出来一定是硬边色带，而真正的径向渐变 egui 没有。
    // 深色的质感来自渐变本身 + 玻璃层，不来自"发光"。
    let _ = (time, motion);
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
        // 渠道设置：滑块
        _ => {
            painter.line_segment([egui::pos2(center.x - r, center.y - 3.0), egui::pos2(center.x + r, center.y - 3.0)], stroke);
            painter.circle_filled(egui::pos2(center.x + 2.0, center.y - 3.0), 2.2, color);
            painter.line_segment([egui::pos2(center.x - r, center.y + 3.5), egui::pos2(center.x + r, center.y + 3.5)], stroke);
            painter.circle_filled(egui::pos2(center.x - 3.0, center.y + 3.5), 2.2, color);
        }
    }
}

/// 分类色：五个入口各一个低饱和色，只做识别用，不做装饰。
pub const ENTRY_TINTS: [Color32; 5] = [
    Color32::from_rgb(96, 156, 240),
    Color32::from_rgb(126, 200, 168),
    Color32::from_rgb(226, 168, 108),
    Color32::from_rgb(180, 150, 228),
    Color32::from_rgb(150, 168, 196),
];

/// 一张入口卡：图标 + 标题 + 说明 + 分类色点，悬停时整卡抬升。
pub fn entry_card(ui: &mut egui::Ui, index: usize, title: &str, subtitle: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(210.0, 112.0), egui::Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(RADIUS_CARD);
    // 悬停时抬升：向上偏移 2px 并加深投影
    let lift = if hovered { -2.0 } else { 0.0 };
    let body = rect.translate(egui::vec2(0.0, lift));
    if hovered {
        painter.rect_filled(
            body.expand(5.0),
            egui::CornerRadius::same(RADIUS_CARD + 4),
            Color32::from_rgba_unmultiplied(0, 0, 0, 46),
        );
    }
    painter.rect_filled(body, radius, if hovered { GLASS_HI } else { GLASS });
    painter.rect_stroke(body, radius, Stroke::new(1.0, EDGE), egui::StrokeKind::Inside);
    painter.line_segment(
        [egui::pos2(body.left() + 16.0, body.top() + 1.0), egui::pos2(body.right() - 16.0, body.top() + 1.0)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
    );
    let tint = ENTRY_TINTS[index.min(ENTRY_TINTS.len() - 1)];
    // 分类色用左侧 3px 竖条表达，比只染图标更明确，也不喧哗。
    painter.rect_filled(
        egui::Rect::from_min_size(body.left_top() + egui::vec2(0.0, 14.0), egui::vec2(3.0, body.height() - 28.0)),
        egui::CornerRadius::same(2),
        tint,
    );
    // 横向布局：图标左、文字右，垂直居中 —— 竖排会让卡片中间出现一段空白。
    let glyph_center = egui::pos2(body.left() + 26.0, body.top() + 34.0);
    glyph(painter, glyph_center, index as u8, tint);
    painter.text(
        egui::pos2(body.left() + 46.0, body.top() + 27.0),
        egui::Align2::LEFT_TOP,
        title,
        egui::FontId::proportional(text::SUBTITLE),
        INK,
    );
    painter.text(
        egui::pos2(body.left() + 46.0, body.top() + 50.0),
        egui::Align2::LEFT_TOP,
        subtitle,
        egui::FontId::proportional(text::MICRO),
        FAINT,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}
