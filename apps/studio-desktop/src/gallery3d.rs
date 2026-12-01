//! 三维图库：一条可以拖动的环形轮播，点一下推近成一张。
//!
//! ## 交互（按爀曦 2026-12-01 的描述重设计）
//!
//! * **左键拖动** —— 横向拖动照片轮播，同时视角**轻微**偏转（最多约 7 度）。
//!   第一版做成了自由绕行相机：拖一下整面墙转半圈。那不是画廊，是三维软件。
//! * **点击图片** —— 相机推近到那张，图片占满视野，旁边出详情与编辑入口。
//! * **一镜到底** —— 从「浏览」到「看清这一张」是连续的推镜，不是跳切。
//!   实现上只有一件事：相机所有参数都朝目标值指数逼近，任何时刻都在路上。
//!
//! ## 为什么用轮播而不是网格
//!
//! 网格里「多」只能靠滚动条表达，一屏四五张；轮播里左右各露出几张的边缘，
//! 不用滚动条就知道两边还有，而当前这张永远是正面最大的。
//!
//! ## 三个踩过坑的约定
//!
//! 1. 世界 y 向上、屏幕 y 向下 —— 投影取负号，四角顺序必须「左上」在前，否则图全倒。
//! 2. 每张图要绕 Y 轴转到朝向圆环外侧，否则侧面的图是斜纸片。
//! 3. 深度排序给画家算法用，远的先画。

use eframe::egui::{self, Pos2, Rect, Vec2};

/// 三维点。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
}

/// 透视相机。
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// 绕 Y 轴转，弧度。0 = 正对。
    pub yaw: f32,
    /// 俯仰，弧度。
    pub pitch: f32,
    /// 相机到 target 的距离。
    pub distance: f32,
    /// 看向哪儿。
    pub target: Vec3,
    /// 焦距：越大视野越窄。
    pub focal: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { yaw: 0.0, pitch: 0.0, distance: 1600.0, target: Vec3::new(0.0, 0.0, 0.0), focal: 900.0 }
    }
}

impl Camera {
    /// 世界坐标 → 屏幕坐标。None 表示在相机后面。
    pub fn project(&self, point: Vec3, viewport: Rect) -> Option<Pos2> {
        let p = Vec3::new(point.x - self.target.x, point.y - self.target.y, point.z - self.target.z);

        let (sy, cy) = self.yaw.sin_cos();
        let x1 = p.x * cy - p.z * sy;
        let z1 = p.x * sy + p.z * cy;
        let y1 = p.y;

        let (sp, cp) = self.pitch.sin_cos();
        let y2 = y1 * cp - z1 * sp;
        let z2 = y1 * sp + z1 * cp;

        let depth = z2 + self.distance;
        if depth <= 1.0 {
            return None;
        }
        let scale = self.focal / depth;
        // 屏幕 y 向下、世界 y 向上 —— 负号在这里。四角顺序因此必须「上」在前。
        Some(viewport.center() + Vec2::new(x1 * scale, -y2 * scale))
    }
}

/// 一张图的位姿。
#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub center: Vec3,
    pub half: Vec2,
    /// 绕 Y 轴旋转。轮播里每张要转到朝外。
    pub yaw: f32,
}

impl Tile {
    /// 四角，顺序：左上、右上、左下、右下（世界坐标，y 向上）。
    pub fn corners(&self) -> [Vec3; 4] {
        let (hw, hh) = (self.half.x, self.half.y);
        let local = [
            Vec3::new(-hw, hh, 0.0),
            Vec3::new(hw, hh, 0.0),
            Vec3::new(-hw, -hh, 0.0),
            Vec3::new(hw, -hh, 0.0),
        ];
        let (s, c) = self.yaw.sin_cos();
        local.map(|p| {
            Vec3::new(
                self.center.x + p.x * c + p.z * s,
                self.center.y + p.y,
                self.center.z - p.x * s + p.z * c,
            )
        })
    }

    /// 投影成屏幕四角；任一角在相机后面就整张不画。
    pub fn screen_quad(&self, camera: &Camera, viewport: Rect) -> Option<[Pos2; 4]> {
        let corners = self.corners();
        let mut out = [Pos2::ZERO; 4];
        for (index, corner) in corners.iter().enumerate() {
            out[index] = camera.project(*corner, viewport)?;
        }
        Some(out)
    }

    pub fn depth(&self, camera: &Camera) -> f32 {
        let dx = self.center.x - camera.target.x;
        let dy = self.center.y - camera.target.y;
        let dz = self.center.z - camera.target.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

/// 相邻两张之间的夹角（弧度）。约 8 度 —— 五张能铺满一屏还留边。
/// 原来 0.33（19 度）配 1450 半径，第 1 张就横移 470 像素，五张全挤出右边。
pub const ANGLE_STEP: f32 = 0.19;
/// 圆环半径。角度小时半径要相应放大，弧长才不会挤在一起。
pub const RING_RADIUS: f32 = 1650.0;
/// 拖动的最大偏转。
pub const MAX_LEAN: f32 = 0.12;
pub const MAX_TILT: f32 = 0.06;
/// 每张图的显示尺寸（世界单位）。相机与布局都读这一个值。
pub const TILE_SIZE: Vec2 = Vec2::new(340.0, 250.0);

/// 轮播状态。所有过渡量都朝目标值指数逼近 —— 这就是「一镜到底」。
#[derive(Clone, Copy, Debug)]
pub struct Carousel {
    pub scroll: f32,
    pub scroll_target: f32,
    pub lean: f32,
    pub tilt: f32,
    pub focus: Option<usize>,
    pub zoom: f32,
    pub zoom_target: f32,
}

impl Default for Carousel {
    fn default() -> Self {
        Self {
            scroll: 0.0,
            scroll_target: 0.0,
            lean: 0.0,
            tilt: 0.0,
            focus: None,
            zoom: 0.0,
            zoom_target: 0.0,
        }
    }
}

impl Carousel {
    /// 拖动：横向滚轮播 + 轻微偏转。
    ///
    /// 横向的主效果是滚轮播，偏转只是伴随。反过来就是三维软件，不是画廊。
    pub fn drag(&mut self, delta: Vec2, count: usize) {
        self.scroll_target -= delta.x / 220.0;
        self.lean = (self.lean - delta.x * 0.0006).clamp(-MAX_LEAN, MAX_LEAN);
        self.tilt = (self.tilt + delta.y * 0.0004).clamp(-MAX_TILT, MAX_TILT);
        self.clamp_scroll(count);
    }

    pub fn wheel(&mut self, scroll_delta: f32, count: usize) {
        self.scroll_target -= scroll_delta / 900.0;
        self.clamp_scroll(count);
    }

    pub fn step(&mut self, by: i32, count: usize) {
        self.scroll_target += by as f32;
        self.clamp_scroll(count);
    }

    pub fn clamp_scroll(&mut self, count: usize) {
        let max = (count.saturating_sub(1)) as f32;
        self.scroll_target = self.scroll_target.clamp(0.0, max.max(0.0));
    }

    /// 松手后偏转回中：画面自己站稳，而不是停在歪着的角度。
    pub fn settle(&mut self) {
        self.lean *= 0.86;
        self.tilt *= 0.86;
    }

    pub fn focus_on(&mut self, index: usize) {
        self.focus = Some(index);
        self.zoom_target = 1.0;
        self.scroll_target = index as f32;
    }

    pub fn blur(&mut self) {
        self.focus = None;
        self.zoom_target = 0.0;
    }

    /// 每帧推进平滑。返回是否还在动。
    pub fn advance(&mut self, dt: f32) -> bool {
        let k = 1.0 - (-dt * 9.0).exp();
        let mut moving = false;
        moving |= Carousel::approach(&mut self.scroll, self.scroll_target, k);
        moving |= Carousel::approach(&mut self.zoom, self.zoom_target, k);
        moving
    }

    /// 一屏大约放几张 —— 用它把相机对准整排的中点。
    ///
    /// ★ 这个数直接决定整排落在画面左右哪一边。
    ///   第一版写死 3.0：五张图实际中点索引是 (5-1)/2 = 2，
    ///   相机看向偏右一格的位置，整排就被推到右边、最后一张被切掉。
    fn visible_span(&self) -> f32 {
        2.0
    }

    fn approach(current: &mut f32, target: f32, rate: f32) -> bool {
        let delta = target - *current;
        if delta.abs() < 0.0005 {
            *current = target;
            false
        } else {
            *current += delta * rate;
            true
        }
    }

    /// 由轮播状态算出相机。相机没有自由变量 —— 这是整套设计的关键。
    pub fn camera(&self, viewport: Rect, count: usize) -> Camera {
        // 焦距按视口宽度给：宽屏看得更开阔，窄屏不至于挤爆。
        let focal = viewport.width().max(600.0) * 1.05;

        // ★ 取景的全部依据是**这一排现在实际占的位置**，不是环上某个固定角度。
        //
        //   前两版都错在这里：
        //   第一版把相机钉在「第 scroll 张」上 —— scroll=0 时第 0 张居中，
        //   其余四张全挤到右边，左半屏空着。
        //   第二版改成「环上 scroll+N 的位置」—— N 是我猜的，五张时猜 3
        //   偏右一格，猜 2 又差一点，而且张数一变就全错。
        //
        //   正确做法：布局出来之后，**量一遍这一排的包围盒**，相机直接看它的中心。
        //   这样不管几张、滚到哪儿、屏幕多宽，都自然居中。
        let tiles = self.layout(count, Vec2::new(TILE_SIZE.x, TILE_SIZE.y));
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_z, mut max_z) = (f32::INFINITY, f32::NEG_INFINITY);
        for tile in &tiles {
            min_x = min_x.min(tile.center.x - tile.half.x);
            max_x = max_x.max(tile.center.x + tile.half.x);
            min_z = min_z.min(tile.center.z);
            max_z = max_z.max(tile.center.z);
        }
        if !min_x.is_finite() {
            return Camera { yaw: self.lean, pitch: self.tilt, distance: 2000.0, target: Vec3::new(0.0, 0.0, 0.0), focal };
        }
        let world_w = (max_x - min_x).max(TILE_SIZE.x);
        let centre = Vec3::new((min_x + max_x) * 0.5, 0.0, (min_z + max_z) * 0.5);

        // 距离：让整排占视口宽度的 84%，两端各留 8% 的余量给人「还有」的感觉。
        // 透视下近的那一端会比远的大，所以再补半个纵深，免得近端顶出画面。
        let want_px = viewport.width().max(400.0) * 0.84;
        let depth_pad = (max_z - min_z).abs() * 0.35;
        let distance = (focal * world_w / want_px).max(700.0) + depth_pad;

        let browse = Camera {
            yaw: self.lean,
            pitch: self.tilt,
            distance,
            target: centre,
            focal,
        };
        if self.zoom <= 0.001 {
            return browse;
        }
        let Some(index) = self.focus else { return browse };
        let Some(tile) = tiles.get(index) else { return browse };
        // 聚焦：相机挪到这张图的正前方，距离缩到让图占屏宽约 70%。
        let focused = Camera {
            yaw: 0.0,
            pitch: 0.0,
            distance: (focal * TILE_SIZE.x / (viewport.width().max(400.0) * 0.7)).max(400.0),
            target: Vec3::new(tile.center.x, 0.0, tile.center.z),
            focal,
        };
        let t = self.zoom.clamp(0.0, 1.0);
        Camera {
            yaw: lerp(browse.yaw, focused.yaw, t),
            pitch: lerp(browse.pitch, focused.pitch, t),
            distance: lerp(browse.distance, focused.distance, t),
            target: Vec3::new(
                lerp(browse.target.x, focused.target.x, t),
                lerp(browse.target.y, focused.target.y, t),
                lerp(browse.target.z, focused.target.z, t),
            ),
            focal: lerp(browse.focal, focused.focal, t),
        }
    }

    /// 布局：把 count 张排成圆环，第 scroll 张在正中。
    pub fn layout(&self, count: usize, size: Vec2) -> Vec<Tile> {
        (0..count)
            .map(|index| {
                let angle = (index as f32 - self.scroll) * ANGLE_STEP;
                Tile {
                    center: Vec3::new(
                        angle.sin() * RING_RADIUS,
                        0.0,
                        (angle.cos() - 1.0) * RING_RADIUS,
                    ),
                    half: size * 0.5,
                    yaw: angle,
                }
            })
            .collect()
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 点是否落在凸四边形内（点选用）。
/// 点是否落在凸四边形内（点选用）。
///
/// quad 的顺序是 `screen_quad()` 给的 **[左上, 右上, 左下, 右下]** ——
/// 注意这不是周界顺序：要按周界走，得用 0 → 1 → 3 → 2。
/// 第一版按 0→1→2→3 走，两个三角形交叉，判据对真实四边形**恒返回 false**：
/// 界面上表现为「怎么点都点不中任何一张图」。
pub fn point_in_quad(point: Pos2, quad: [Pos2; 4]) -> bool {
    // 绕周界一圈：左上、右上、右下、左下。
    let ring = [quad[0], quad[1], quad[3], quad[2]];
    let mut sign = 0.0f32;
    for i in 0..4 {
        let a = ring[i];
        let b = ring[(i + 1) % 4];
        let cross = (b.x - a.x) * (point.y - a.y) - (b.y - a.y) * (point.x - a.x);
        if cross.abs() < 1e-6 {
            continue;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn viewport() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1200.0, 800.0))
    }

    #[test]
    fn a_point_at_the_target_lands_on_the_screen_centre() {
        let camera = Camera::default();
        let projected = camera.project(camera.target, viewport()).expect("靶心不该在相机后面");
        let center = viewport().center();
        assert!((projected.x - center.x).abs() < 0.01);
        assert!((projected.y - center.y).abs() < 0.01);
    }

    #[test]
    fn the_top_left_corner_lands_above_the_bottom_left_on_screen() {
        // 锁「图不能倒」。
        let camera = Camera::default();
        let tile = Tile { center: Vec3::new(0.0, 0.0, 0.0), half: Vec2::new(50.0, 50.0), yaw: 0.0 };
        let q = tile.screen_quad(&camera, viewport()).unwrap();
        assert!(q[0].y < q[2].y, "左上角必须比左下角更靠上");
        assert!(q[1].y < q[3].y, "右上角必须比右下角更靠上");
        assert!(q[0].x < q[1].x, "左上角必须比右上角更靠左");
    }

    #[test]
    fn dragging_scrolls_the_carousel_more_than_it_turns_the_camera() {
        // 锁这次重设计的核心判据：拖动主要是滚轮播，视角只是轻微跟随。
        let mut carousel = Carousel::default();
        carousel.drag(Vec2::new(-440.0, 0.0), 10);
        assert!((carousel.scroll_target - 2.0).abs() < 0.01, "scroll={}", carousel.scroll_target);
        assert!(carousel.lean.abs() <= MAX_LEAN + 1e-6, "lean={}", carousel.lean);
        assert!(MAX_LEAN < 0.2, "偏转上限必须很小，否则又变成绕行了");
    }

    #[test]
    fn scroll_is_clamped_to_the_available_images() {
        let mut carousel = Carousel::default();
        carousel.drag(Vec2::new(-100000.0, 0.0), 5);
        assert!((carousel.scroll_target - 4.0).abs() < 0.01, "最多停到最后一张");
        carousel.drag(Vec2::new(100000.0, 0.0), 5);
        assert!(carousel.scroll_target.abs() < 0.01, "最多回到第一张");
    }

    #[test]
    fn focus_pushes_the_camera_towards_the_clicked_image() {
        let vit = viewport();
        let mut carousel = Carousel::default();
        let browse = carousel.camera(vit, 5);
        carousel.focus_on(2);
        carousel.zoom = 1.0;
        let focused = carousel.camera(vit, 5);
        assert!(focused.distance < browse.distance * 0.5, "聚焦要明显推近");
        let angle = 2.0 * ANGLE_STEP;
        let want_x = angle.sin() * RING_RADIUS;
        assert!((focused.target.x - want_x).abs() < 1.0, "相机要看向被点的那张");
    }

    #[test]
    fn the_camera_moves_continuously_between_browse_and_focus() {
        let vit = viewport();
        let mut carousel = Carousel::default();
        carousel.focus_on(1);
        let mut previous = f32::INFINITY;
        for step in 0..=10 {
            carousel.zoom = step as f32 / 10.0;
            let distance = carousel.camera(vit, 5).distance;
            assert!(distance <= previous + 0.01, "距离必须单调递减，第 {step} 步反了");
            previous = distance;
        }
    }

    #[test]
    fn advancing_converges_and_reports_when_it_has_stopped() {
        let mut carousel = Carousel::default();
        carousel.focus_on(3);
        for _ in 0..200 {
            carousel.advance(1.0 / 60.0);
        }
        assert!((carousel.scroll - 3.0).abs() < 0.01, "scroll={}", carousel.scroll);
        assert!((carousel.zoom - 1.0).abs() < 0.01, "zoom={}", carousel.zoom);
        assert!(!carousel.advance(1.0 / 60.0), "到目标后不该再报还在动");
    }

    #[test]
    fn each_tile_faces_outwards_from_the_ring() {
        let carousel = Carousel::default();
        let tiles = carousel.layout(5, Vec2::new(300.0, 220.0));
        // 断言方向，不钉死数值 —— ANGLE_STEP 会随取景反复调整，
        // 钉死绝对值会让每次调参都得改测试，那是测试在拖累设计。
        assert_eq!(tiles[0].yaw, 0.0, "scroll=0 时第 0 张正对相机");
        assert!(tiles[2].yaw > tiles[1].yaw, "越往右转得越多");
        assert!(tiles[1].yaw > 0.0, "中心右侧往正方向转");
        // 把轮播推到中间，左右两侧才会出现相反符号。
        let mut centred = carousel;
        centred.scroll = 1.0;
        let tiles = centred.layout(3, Vec2::new(300.0, 220.0));
        assert!(tiles[0].yaw < 0.0, "中心左侧应为负: {}", tiles[0].yaw);
        assert!(tiles[2].yaw > 0.0, "中心右侧应为正: {}", tiles[2].yaw);
        assert!((tiles[1].yaw).abs() < 1e-6, "中间那张正对相机");
    }

    #[test]
    fn the_centre_tile_sits_at_the_front_of_the_ring() {
        let carousel = Carousel::default();
        let tiles = carousel.layout(3, Vec2::new(300.0, 220.0));
        assert!(tiles[0].center.z.abs() < 0.01, "z={}", tiles[0].center.z);
        assert!(tiles[1].center.z < -1.0);
        assert!(tiles[2].center.z < -1.0);
    }

    #[test]
    fn hit_testing_finds_the_clicked_quad() {
        // 顺序必须是 screen_quad 的约定：[左上, 右上, 左下, 右下]。
        let quad = [pos2(0.0, 0.0), pos2(100.0, 0.0), pos2(0.0, 100.0), pos2(100.0, 100.0)];
        assert!(point_in_quad(pos2(50.0, 50.0), quad), "正中间应当在里面");
        assert!(point_in_quad(pos2(5.0, 5.0), quad), "靠近左上角也该命中");
        assert!(!point_in_quad(pos2(150.0, 50.0), quad), "右边外面不该命中");
        assert!(!point_in_quad(pos2(50.0, -10.0), quad), "上方外面不该命中");
        assert!(!point_in_quad(pos2(50.0, 150.0), quad), "下方外面不该命中");
    }
}
