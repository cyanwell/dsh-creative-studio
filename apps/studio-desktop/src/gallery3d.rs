//! 三维图库：把作品排进一个可以绕行的空间。
//!
//! 为什么值得做：二维网格里「多」只能靠滚动表达，一屏就是四五张；
//! 三维空间里同样的屏幕能放下**一排有纵深的东西**，而"再往里还有"是自然的。
//!
//! 三层结构，和画布那套刻意分开：
//!   1. `Camera` 只管「从哪儿看」——yaw/pitch/distance/target。
//!   2. `project` 把世界坐标投到屏幕，唯一一次透视除法发生在它里面。
//!   3. 布局（`layout`）只决定每张图在世界里的四个角，不碰投影。
//!
//! ★ 为什么不用真 3D 引擎：这里只要一个绕行相机加四边形贴图，
//!   egui 的 Mesh 已经能给任意四边形贴纹理，引一个 wgpu 管线是杀鸡用牛刀。

use eframe::egui::{self, Pos2, Rect, Vec2};

/// 三维点。用 f32 就够：这里的坐标量级是「几百张图 × 几百像素」。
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

/// 绕行相机。
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// 绕 Y 轴转，单位弧度。0 = 正对。
    pub yaw: f32,
    /// 俯仰，单位弧度。正值 = 从上往下看。
    pub pitch: f32,
    /// 相机到 target 的距离。
    pub distance: f32,
    /// 看向哪儿（世界坐标）。
    pub target: Vec3,
    /// 焦距：越大视野越窄、透视越平。屏幕高度的 1.2 倍是个舒服的值。
    pub focal: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.0,
            pitch: 0.22,
            distance: 1400.0,
            target: Vec3::new(0.0, 0.0, 0.0),
            focal: 900.0,
        }
    }
}

pub const MIN_DISTANCE: f32 = 420.0;
pub const MAX_DISTANCE: f32 = 4200.0;
/// 俯仰限制：别让相机翻到墙后面去。
pub const MIN_PITCH: f32 = -0.9;
pub const MAX_PITCH: f32 = 0.9;

impl Camera {
    /// 世界坐标 → 屏幕坐标。返回 None 表示这个点在相机后面（不能画）。
    ///
    /// 顺序：先减 target 平移到相机原点，再反向旋转把世界转正，
    /// 最后沿 Z 推出去做透视除法。**顺序错了图像会绕着自己转**，这是最容易踩的坑。
    pub fn project(&self, point: Vec3, viewport: Rect) -> Option<Pos2> {
        let p = Vec3::new(point.x - self.target.x, point.y - self.target.y, point.z - self.target.z);

        // 反向 yaw（绕 Y）
        let (sy, cy) = self.yaw.sin_cos();
        let x1 = p.x * cy - p.z * sy;
        let z1 = p.x * sy + p.z * cy;
        let y1 = p.y;

        // 反向 pitch（绕 X）
        let (sp, cp) = self.pitch.sin_cos();
        let y2 = y1 * cp - z1 * sp;
        let z2 = y1 * sp + z1 * cp;

        // 推到相机前方
        let depth = z2 + self.distance;
        // 太近的点会投影到无穷远，直接丢掉。
        if depth <= 1.0 {
            return None;
        }
        let scale = self.focal / depth;
        let screen = viewport.center() + Vec2::new(x1 * scale, -y2 * scale);
        Some(screen)
    }

    /// 绕行拖拽：水平改 yaw，垂直改 pitch。
    ///
    /// yaw 不夹紧（可以绕一整圈），pitch 夹紧 —— 翻过头会看到"地板背面"，
    /// 而那在只有一层图片的世界里是空的。
    pub fn orbit(&mut self, delta: Vec2) {
        self.yaw = (self.yaw - delta.x * 0.006).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + delta.y * 0.004).clamp(MIN_PITCH, MAX_PITCH);
    }

    /// 滚轮推拉。
    pub fn dolly(&mut self, scroll: f32) {
        let factor = (1.0 + scroll * 0.0016).clamp(0.9, 1.1);
        self.distance = (self.distance / factor).clamp(MIN_DISTANCE, MAX_DISTANCE);
    }

    /// 把整面墙框进视野（初始定位用）。
    pub fn fit(&mut self, wall: Rect, viewport: Rect) {
        // 让墙的宽度大约占屏幕的 70%。
        let want = wall.width().max(1.0) / (viewport.width().max(1.0) * 0.7);
        self.distance = (self.focal * want).clamp(MIN_DISTANCE, MAX_DISTANCE);
        self.target = Vec3::new(wall.center().x, wall.center().y, 0.0);
    }
}

/// 一张图在世界里的位置与尺寸。
#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub center: Vec3,
    pub half: Vec2,
}

impl Tile {
    /// 四个角，顺序：左上、右上、左下、右下。
    ///
    /// ★ 顺序必须与 `paint_quad_textured` 的 UV 约定一致，否则图会镜像或翻转。
    pub fn corners(&self) -> [Vec3; 4] {
        let (x, y) = (self.center.x, self.center.y);
        let (hw, hh) = (self.half.x, self.half.y);
        [
            Vec3::new(x - hw, y - hh, self.center.z),
            Vec3::new(x + hw, y - hh, self.center.z),
            Vec3::new(x - hw, y + hh, self.center.z),
            Vec3::new(x + hw, y + hh, self.center.z),
        ]
    }

    /// 把这四个角投到屏幕。任何一个角在相机后面就返回 None（整张不画）。
    pub fn screen_quad(&self, camera: &Camera, viewport: Rect) -> Option<[Pos2; 4]> {
        let corners = self.corners();
        let mut out = [Pos2::ZERO; 4];
        for (index, corner) in corners.iter().enumerate() {
            out[index] = camera.project(*corner, viewport)?;
        }
        Some(out)
    }

    /// 中心到相机的深度，用来做画家算法排序（远的先画）。
    pub fn depth(&self, camera: &Camera) -> f32 {
        let dx = self.center.x - camera.target.x;
        let dy = self.center.y - camera.target.y;
        let dz = self.center.z - camera.target.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

/// 把 n 张图排成一个**微微内凹的弧形墙**。
///
/// 为什么不用平面：平面墙转动时总有一下子整面消失在侧面；
/// 弧面从任何角度看都还有东西在，更像一个"空间"而不是"一张纸"。
pub fn layout_arc(count: usize, columns: usize, tile_w: f32, tile_h: f32, gap: f32) -> Vec<Tile> {
    let columns = columns.max(1);
    let mut tiles = Vec::with_capacity(count);
    let radius = (tile_w + gap) * columns as f32 / std::f32::consts::PI.max(1.0);
    for index in 0..count {
        let col = index % columns;
        let row = index / columns;
        // 横向铺开成一段圆弧。
        let span = (tile_w + gap) * columns as f32;
        let t = if columns > 1 {
            col as f32 / (columns - 1) as f32
        } else {
            0.5
        };
        let angle = (t - 0.5) * (span / radius.max(1.0));
        tiles.push(Tile {
            center: Vec3::new(angle.sin() * radius, row as f32 * (tile_h + gap), (angle.cos() - 1.0) * radius),
            half: Vec2::new(tile_w * 0.5, tile_h * 0.5),
        });
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn viewport() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), Vec2::new(1000.0, 800.0))
    }

    #[test]
    fn a_point_at_the_target_lands_on_the_screen_centre() {
        let camera = Camera::default();
        let projected = camera.project(camera.target, viewport()).expect("靶心不该在相机后面");
        let center = viewport().center();
        assert!((projected.x - center.x).abs() < 0.01, "{projected:?} vs {center:?}");
        assert!((projected.y - center.y).abs() < 0.01, "{projected:?} vs {center:?}");
    }

    #[test]
    fn things_further_away_shrink_towards_the_centre() {
        // ★ 方向别搞反：相机在 +Z 方向看向原点，所以 **z 越负越远**……
        //   不对 —— 见 project()：depth = z2 + distance，z 越大 depth 越大 = 越远。
        //   最初这条测试写成 z=-600 当「远」，结果测出来"远的反而更宽"，
        //   是测试错了不是公式错了。
        let camera = Camera::default();
        let near = Tile { center: Vec3::new(100.0, 0.0, -400.0), half: Vec2::splat(50.0) };
        let far = Tile { center: Vec3::new(100.0, 0.0, 600.0), half: Vec2::splat(50.0) };
        let near_q = near.screen_quad(&camera, viewport()).unwrap();
        let far_q = far.screen_quad(&camera, viewport()).unwrap();
        let near_w = (near_q[1].x - near_q[0].x).abs();
        let far_w = (far_q[1].x - far_q[0].x).abs();
        assert!(far_w < near_w, "远的应当更窄: near={near_w} far={far_w}");
    }

    #[test]
    fn points_behind_the_camera_are_rejected() {
        let mut camera = Camera::default();
        camera.distance = 100.0;
        let behind = Vec3::new(0.0, 0.0, -500.0);
        assert!(camera.project(behind, viewport()).is_none(), "相机后面的点不该投影出来");
    }

    #[test]
    fn orbiting_changes_the_projection_but_keeps_the_target_centred() {
        let mut camera = Camera::default();
        let before = camera.project(Vec3::new(300.0, 0.0, 0.0), viewport()).unwrap();
        camera.orbit(Vec2::new(120.0, 0.0));
        let after = camera.project(Vec3::new(300.0, 0.0, 0.0), viewport()).unwrap();
        assert!((before.x - after.x).abs() > 1.0, "转头之后同一个点该移动");
        // 靶心仍在屏幕中心 —— 这是"绕行"而不是"平移"的判据。
        let centre = camera.project(camera.target, viewport()).unwrap();
        assert!((centre.x - viewport().center().x).abs() < 0.01);
        assert!((centre.y - viewport().center().y).abs() < 0.01);
    }

    #[test]
    fn pitch_is_clamped_but_yaw_wraps() {
        let mut camera = Camera::default();
        for _ in 0..500 {
            camera.orbit(Vec2::new(0.0, 100.0));
        }
        assert!(camera.pitch <= MAX_PITCH + 1e-4, "pitch={}", camera.pitch);
        for _ in 0..500 {
            camera.orbit(Vec2::new(0.0, -100.0));
        }
        assert!(camera.pitch >= MIN_PITCH - 1e-4, "pitch={}", camera.pitch);
        // yaw 可以绕任意多圈，始终落在 [0, 2π)
        assert!(camera.yaw >= 0.0 && camera.yaw < std::f32::consts::TAU);
    }

    #[test]
    fn dolly_is_clamped() {
        let mut camera = Camera::default();
        for _ in 0..400 {
            camera.dolly(1000.0);
        }
        assert!(camera.distance >= MIN_DISTANCE - 1.0, "distance={}", camera.distance);
        for _ in 0..400 {
            camera.dolly(-1000.0);
        }
        assert!(camera.distance <= MAX_DISTANCE + 1.0, "distance={}", camera.distance);
    }

    #[test]
    fn arc_layout_keeps_columns_on_one_row_and_curves_back() {
        let tiles = layout_arc(12, 4, 200.0, 140.0, 20.0);
        assert_eq!(tiles.len(), 12);
        // 第一行的四张 y 相同
        let row0: Vec<f32> = tiles[..4].iter().map(|t| t.center.y).collect();
        assert!(row0.windows(2).all(|w| (w[0] - w[1]).abs() < 0.01), "{row0:?}");
        // 弧面：两端比中间更靠后（z 更小）
        let mid_z = tiles[1].center.z;
        let edge_z = tiles[0].center.z;
        assert!(edge_z < mid_z + 1.0, "两端应当不比中间更靠前: edge={edge_z} mid={mid_z}");
    }

    #[test]
    fn tile_corner_order_matches_the_texture_convention() {
        let tile = Tile { center: Vec3::new(0.0, 0.0, 0.0), half: Vec2::new(10.0, 5.0) };
        let c = tile.corners();
        // 左上、右上、左下、右下
        assert_eq!(c[0], Vec3::new(-10.0, -5.0, 0.0));
        assert_eq!(c[1], Vec3::new(10.0, -5.0, 0.0));
        assert_eq!(c[2], Vec3::new(-10.0, 5.0, 0.0));
        assert_eq!(c[3], Vec3::new(10.0, 5.0, 0.0));
    }
}
