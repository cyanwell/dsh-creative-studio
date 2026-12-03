//! 三维图库：一条可以拖动的环形轮播，点一下推近成一张。
//!
//! ## 交互（月下星环 3D 展厅重设计）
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

use eframe::egui::{Pos2, Rect, Vec2};

/// 三维展厅中反射地平面的世界 Y 坐标。
pub const FLOOR_Y: f32 = -185.0;

/// 三维展厅阵型：切换时所有作品在 3D 空间内连续飞向新坐标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Formation {
    /// 月影星环：大弧度悬浮环绕，居中最大。
    Ring,
    /// 螺旋星梯：作品沿三维螺旋轨道攀升回旋。
    Helix,
    /// 星幕巨墙：微弯弧面多行影院阵列，适合全局纵览。
    Wall,
}

impl Formation {
    pub const ALL: [Self; 3] = [Self::Ring, Self::Helix, Self::Wall];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ring => "星环",
            Self::Helix => "螺旋星梯",
            Self::Wall => "弧面巨幕",
        }
    }
}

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

    /// 投影地面（世界 y = floor_y）上的一点，给三维透视星轨地网使用。
    pub fn project_floor(&self, x: f32, z: f32, floor_y: f32, viewport: Rect) -> Option<Pos2> {
        self.project(Vec3::new(x, floor_y, z), viewport)
    }

    /// 计算世界点在相机视空间里的真实深度（越大越远）。
    pub fn view_depth(&self, point: Vec3) -> f32 {
        let p = Vec3::new(point.x - self.target.x, point.y - self.target.y, point.z - self.target.z);
        let (sy, cy) = self.yaw.sin_cos();
        let z1 = p.x * sy + p.z * cy;
        let (sp, cp) = self.pitch.sin_cos();
        let z2 = p.y * sp + z1 * cp;
        z2 + self.distance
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

    /// 视空间精确深度（考虑相机偏转与俯仰），画家算法按远到近排序用。
    pub fn view_depth(&self, camera: &Camera) -> f32 {
        camera.view_depth(self.center)
    }

    /// 计算关于地平面 `y = floor_y` 的镜面倒影屏幕四角（贴近地面为上沿，向下延伸淡出）。
    ///
    /// 返回顺序为 `[倒影左上, 倒影右上, 倒影左下, 倒影右下]`，
    /// 其中倒影上沿对应原图底部（v=1），倒影下沿对应原图中上部（v=0.35）。
    pub fn reflection_quad(&self, camera: &Camera, viewport: Rect, floor_y: f32) -> Option<[Pos2; 4]> {
        let corners = self.corners();
        // corners: [0=左上, 1=右上, 2=左下, 3=右下]
        // 镜面反射 y' = 2 * floor_y - y，且把倒影高度温柔压缩到 55% 以形成玻璃地板消逝感
        let mirror = |p: Vec3, compress: f32| -> Vec3 {
            let gap = (p.y - floor_y).max(0.0);
            Vec3::new(p.x, floor_y - gap * compress, p.z)
        };
        let top_l = mirror(corners[2], 0.35);
        let top_r = mirror(corners[3], 0.35);
        let bot_l = Vec3::new(corners[0].x, top_l.y - self.half.y * 0.92, corners[0].z);
        let bot_r = Vec3::new(corners[1].x, top_r.y - self.half.y * 0.92, corners[1].z);
        Some([
            camera.project(top_l, viewport)?,
            camera.project(top_r, viewport)?,
            camera.project(bot_l, viewport)?,
            camera.project(bot_r, viewport)?,
        ])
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

/// 帧率无关动效允许的安全 `dt` 范围（1000Hz..20Hz）。
const MIN_DT: f32 = 0.001;
const MAX_DT: f32 = 0.05;
/// 二阶弹簧内部子步上限（120Hz），确保大刚度与任意帧率下绝对稳定。
const MAX_SPRING_SUBSTEP: f32 = 1.0 / 120.0;

/// 轮播状态。所有过渡量都由帧率无关的物理弹簧 / 指数阻尼驱动 —— 这就是丝绸般的「一镜到底」。
#[derive(Clone, Copy, Debug)]
pub struct Carousel {
    pub scroll: f32,
    pub scroll_target: f32,
    pub scroll_vel: f32,
    pub lean: f32,
    pub tilt: f32,
    pub look_yaw: f32,
    pub look_pitch: f32,
    pub focus: Option<usize>,
    pub zoom: f32,
    pub zoom_target: f32,
    pub formation: Formation,
    pub formation_prev: Formation,
    pub formation_blend: f32,
    pub auto_orbit: bool,

    // ---- 帧率无关物理内核内部状态（保持 Copy，不破坏外部公开字段兼容）----
    scroll_spring_vel: f32,
    zoom_vel: f32,
    formation_vel: f32,
    lean_vel: f32,
    tilt_vel: f32,
    look_target_yaw: f32,
    look_target_pitch: f32,
    want_settle: bool,
    last_dt: f32,
    orbit_dir: f32,
    // 悬停推近双槽弹簧：同时驱动当前悬停卡跃起与上一离开卡回落
    hover_driven: bool,
    hover_index: Option<usize>,
    hover_amount: f32,
    hover_vel: f32,
    hover_prev_index: Option<usize>,
    hover_prev_amount: f32,
    hover_prev_vel: f32,
    // 聚焦退出锚点 & 聚焦态切图平滑滑轨 & 3D 展厅入场推镜
    focus_anchor: Option<usize>,
    focus_prev: Option<usize>,
    focus_switch_t: f32,
    focus_switch_vel: f32,
    focus_switch_dir: f32,
    enter_t: f32,
    enter_vel: f32,
}

impl Default for Carousel {
    fn default() -> Self {
        Self {
            scroll: 0.0,
            scroll_target: 0.0,
            scroll_vel: 0.0,
            lean: 0.0,
            tilt: 0.0,
            look_yaw: 0.0,
            look_pitch: 0.0,
            focus: None,
            zoom: 0.0,
            zoom_target: 0.0,
            formation: Formation::Ring,
            formation_prev: Formation::Ring,
            formation_blend: 1.0,
            auto_orbit: false,
            scroll_spring_vel: 0.0,
            zoom_vel: 0.0,
            formation_vel: 0.0,
            lean_vel: 0.0,
            tilt_vel: 0.0,
            look_target_yaw: 0.0,
            look_target_pitch: 0.0,
            want_settle: false,
            last_dt: 1.0 / 60.0,
            orbit_dir: 1.0,
            hover_driven: false,
            hover_index: None,
            hover_amount: 0.0,
            hover_vel: 0.0,
            hover_prev_index: None,
            hover_prev_amount: 0.0,
            hover_prev_vel: 0.0,
            focus_anchor: None,
            focus_prev: None,
            focus_switch_t: 1.0,
            focus_switch_vel: 0.0,
            focus_switch_dir: 0.0,
            enter_t: 1.0,
            enter_vel: 0.0,
        }
    }
}

impl Carousel {
    /// 拖动：横向滚轮播 + 轻微偏转，同时按真实帧间隔估算帧率无关惯性初速度。
    ///
    /// 横向的主效果是滚轮播，偏转只是伴随。反过来就是三维软件，不是画廊。
    pub fn drag(&mut self, delta: Vec2, count: usize) {
        self.drag_with_dt(delta, count, self.last_dt);
    }

    /// 显式带真实 `dt` 的拖动入口，保证 60Hz / 120Hz / 144Hz 甩出手感完全一致。
    pub fn drag_with_dt(&mut self, delta: Vec2, count: usize, dt: f32) {
        self.auto_orbit = false;
        self.want_settle = false;
        self.lean_vel = 0.0;
        self.tilt_vel = 0.0;

        let dt = sanitize_dt(dt);
        let step = -delta.x / 220.0;
        self.scroll_target += step;
        // 帧率无关瞬时角速度 + 指数低通滤波（避免单帧指针抖动造成飞轮突变）
        let inst_vel = (step / dt).clamp(-16.0, 16.0);
        let vel_alpha = exp_damp(26.0, dt);
        self.scroll_vel += (inst_vel - self.scroll_vel) * vel_alpha;

        self.lean = (self.lean - delta.x * 0.0006).clamp(-MAX_LEAN, MAX_LEAN);
        self.tilt = (self.tilt + delta.y * 0.0004).clamp(-MAX_TILT, MAX_TILT);
        self.clamp_scroll(count);
    }

    /// 悬停人眼微视差：记录归一化指针目标，在 [`Self::advance`] 中按真实 `dt` 指数阻尼平滑追踪。
    pub fn set_look(&mut self, norm_x: f32, norm_y: f32) {
        self.look_target_yaw = norm_x.clamp(-1.0, 1.0) * 0.055;
        self.look_target_pitch = -norm_y.clamp(-1.0, 1.0) * 0.035;
    }

    /// 更新当前悬停命中的 3D 卡片，驱动双槽平滑推近/回落物理弹簧。
    ///
    /// 切换悬停卡片时，旧卡平滑退回原位、新卡同时沿法线轻盈跃起，彻底消除硬跳感。
    pub fn set_hover(&mut self, hovered: Option<usize>) {
        self.hover_driven = true;
        if hovered == self.hover_index {
            return;
        }
        // 把正在抬起的旧卡移交至退场槽，保证跨卡划过时双卡交叉柔滑过渡
        if self.hover_index.is_some() && self.hover_amount > 0.01 {
            self.hover_prev_index = self.hover_index;
            self.hover_prev_amount = self.hover_amount;
            self.hover_prev_vel = self.hover_vel;
        }
        // 若新悬停的正是刚刚还在退场的旧卡，顺势接管它的当前进度避免顿挫
        if hovered.is_some() && hovered == self.hover_prev_index {
            self.hover_index = hovered;
            self.hover_amount = self.hover_prev_amount;
            self.hover_vel = self.hover_prev_vel;
            self.hover_prev_index = None;
            self.hover_prev_amount = 0.0;
            self.hover_prev_vel = 0.0;
        } else {
            self.hover_index = hovered;
            self.hover_amount = 0.0;
            self.hover_vel = 0.0;
        }
    }

    /// 查询某张作品卡片当前的平滑悬停推近权重（`0.0..=1.0`，微弹时可略超 1.0）。
    pub fn hover_weight(&self, index: usize) -> f32 {
        if self.focus.is_some() {
            return 0.0;
        }
        let mut w = 0.0f32;
        if self.hover_index == Some(index) {
            w = w.max(self.hover_amount);
        }
        if self.hover_prev_index == Some(index) {
            w = w.max(self.hover_prev_amount);
        }
        w.clamp(0.0, 1.15)
    }

    pub fn set_formation(&mut self, next: Formation) {
        if self.formation != next {
            self.formation_prev = self.formation;
            self.formation = next;
            self.formation_blend = 0.0;
            self.formation_vel = 0.0;
            if self.focus.is_some() {
                self.blur();
            }
        }
    }

    pub fn wheel(&mut self, scroll_delta: f32, count: usize) {
        self.auto_orbit = false;
        self.scroll_vel = 0.0;
        self.scroll_target -= scroll_delta / 900.0;
        self.clamp_scroll(count);
    }

    pub fn step(&mut self, by: i32, count: usize) {
        self.auto_orbit = false;
        self.scroll_vel = 0.0;
        let max_idx = count.saturating_sub(1) as f32;
        let base = if let Some(cur) = self.focus {
            cur as f32
        } else {
            self.scroll_target.round()
        };
        let target = (base + by as f32).clamp(0.0, max_idx);
        self.scroll_target = target;
        if self.focus.is_some() && count > 0 {
            let next = target.round() as usize;
            self.focus_on(next);
        }
    }

    pub fn clamp_scroll(&mut self, count: usize) {
        let max = (count.saturating_sub(1)) as f32;
        self.scroll_target = self.scroll_target.clamp(0.0, max.max(0.0));
    }

    /// 松手后偏转回中：标记进入回正态，由 [`Self::advance`] 按真实 `dt` 物理弹簧回正。
    pub fn settle(&mut self) {
        self.want_settle = true;
    }

    /// 显式按真实 `dt` 推进视角偏转回正（帧率无关临界阻尼弹簧），返回是否仍在回正。
    pub fn settle_dt(&mut self, dt: f32) -> bool {
        let dt = sanitize_dt(dt);
        let mut moving = false;
        moving |= step_critically_damped(&mut self.lean, &mut self.lean_vel, 0.0, 11.0, dt);
        moving |= step_critically_damped(&mut self.tilt, &mut self.tilt_vel, 0.0, 11.0, dt);
        if !moving {
            self.want_settle = false;
        }
        moving
    }

    pub fn focus_on(&mut self, index: usize) {
        self.auto_orbit = false;
        self.scroll_vel = 0.0;
        let prev = self.focus.or(self.focus_anchor);
        if let Some(prev_idx) = prev {
            if prev_idx != index && self.zoom > 0.05 {
                self.focus_prev = Some(prev_idx);
                self.focus_switch_t = 0.0;
                self.focus_switch_vel = 0.0;
                self.focus_switch_dir = if index > prev_idx { 1.0 } else { -1.0 };
            } else if prev_idx == index {
                self.focus_prev = None;
                self.focus_switch_t = 1.0;
                self.focus_switch_vel = 0.0;
            }
        } else {
            self.focus_prev = None;
            self.focus_switch_t = 1.0;
            self.focus_switch_vel = 0.0;
            self.focus_switch_dir = 0.0;
        }
        self.focus = Some(index);
        self.focus_anchor = Some(index);
        self.zoom_target = 1.0;
        self.scroll_target = index as f32;
    }

    pub fn blur(&mut self) {
        if let Some(idx) = self.focus {
            self.focus_anchor = Some(idx);
        }
        self.focus = None;
        self.zoom_target = 0.0;
        if self.zoom <= 0.002 && self.zoom_vel.abs() < 0.005 {
            self.zoom = 0.0;
            self.zoom_vel = 0.0;
            self.focus_anchor = None;
            self.focus_prev = None;
            self.focus_switch_t = 1.0;
            self.focus_switch_vel = 0.0;
        }
    }

    /// 触发 3D 展厅远景推镜入场动效（从平面总览切入 3D 星环展厅时调用）。
    pub fn trigger_enter(&mut self) {
        self.enter_t = 0.0;
        self.enter_vel = 0.0;
    }

    /// 视觉上正在聚焦的作品索引：聚焦态返回 `focus`，退回星环的拉出过渡期间继续锚定 `focus_anchor`。
    #[inline]
    pub fn visual_focus(&self) -> Option<usize> {
        self.focus.or(self.focus_anchor)
    }

    /// 聚焦态切图时刚刚离开的上一张作品索引（切图滑轨收敛后自动清空）。
    #[inline]
    pub fn focus_prev(&self) -> Option<usize> {
        self.focus_prev
    }

    /// 当前是否处于聚焦态或正在从聚焦态平滑拉出回星环总览。
    #[inline]
    pub fn is_focusing_or_exiting(&self) -> bool {
        self.focus.is_some() || (self.focus_anchor.is_some() && self.zoom > 0.002)
    }

    /// 右侧琉璃详情卡片的平滑显示系数（`0.0..=1.0`）。
    ///
    /// 将 `zoom` 在 `[0.35, 0.92]` 区间做 smoothstep 映射：
    /// 推镜进入时柔和渐显滑入，退回星环时随相机拉远平滑渐隐滑出，避免阈值硬闪现。
    #[inline]
    pub fn focus_panel_alpha(&self) -> f32 {
        if self.visual_focus().is_none() {
            return 0.0;
        }
        let norm = ((self.zoom - 0.35) / (0.92 - 0.35)).clamp(0.0, 1.0);
        smoothstep(norm)
    }

    /// 聚焦态切换作品的平滑插值进度（`0.0..=1.0`，非切图稳态返回 `1.0`）。
    #[inline]
    pub fn focus_switch_progress(&self) -> f32 {
        smoothstep(self.focus_switch_t)
    }

    /// 聚焦态切换作品的方向（`+1.0` 下一张 / `-1.0` 上一张 / `0.0` 无）。
    #[inline]
    pub fn focus_switch_dir(&self) -> f32 {
        self.focus_switch_dir
    }

    /// 3D 展厅入场推镜平滑进度（`0.0..=1.0`，稳态为 `1.0`）。
    #[inline]
    pub fn enter_alpha(&self) -> f32 {
        smoothstep(self.enter_t)
    }

    /// 帧率无关的核心动效推进（自动将 `dt` 钳位在 `[0.001, 0.05]`）。返回是否仍在运动。
    pub fn advance(&mut self, dt: f32) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return self.is_animating();
        }
        let dt = sanitize_dt(dt);
        self.last_dt = dt;
        let mut moving = false;

        // 1. 轮播角度相位：临界阻尼二阶弹簧（起步丝滑、收刹利落、零眩晕来回晃）
        moving |= step_critically_damped(
            &mut self.scroll,
            &mut self.scroll_spring_vel,
            self.scroll_target,
            12.5,
            dt,
        );

        // 2. 一镜到底推镜：电影滑轨临界阻尼二阶弹簧，严格钳位在 [0, 1]
        moving |= step_critically_damped(
            &mut self.zoom,
            &mut self.zoom_vel,
            self.zoom_target.clamp(0.0, 1.0),
            11.5,
            dt,
        );
        self.zoom = self.zoom.clamp(0.0, 1.0);

        // 3. 三维阵型形变：丝绒临界阻尼二阶弹簧，严格钳位在 [0, 1]
        if self.formation_blend < 1.0 || self.formation_vel.abs() >= 0.002 {
            moving |= step_critically_damped(
                &mut self.formation_blend,
                &mut self.formation_vel,
                1.0,
                9.5,
                dt,
            );
            self.formation_blend = self.formation_blend.clamp(0.0, 1.0);
        }

        // 4. 人眼微视差：帧率无关平滑指数阻尼
        let k_look = exp_damp(10.5, dt);
        moving |= Self::approach(&mut self.look_yaw, self.look_target_yaw, k_look);
        moving |= Self::approach(&mut self.look_pitch, self.look_target_pitch, k_look);

        // 5. 松手偏转回正：帧率无关临界阻尼弹簧
        if self.want_settle {
            moving |= self.settle_dt(dt);
        }

        // 6. 悬停法线跃起 / 回落双槽物理弹簧
        if self.hover_driven {
            let hover_target = if self.hover_index.is_some() && self.focus.is_none() {
                1.0
            } else {
                0.0
            };
            moving |= step_damped_spring(
                &mut self.hover_amount,
                &mut self.hover_vel,
                hover_target,
                320.0,
                28.0,
                dt,
            );
            if self.hover_amount < 0.0 {
                self.hover_amount = 0.0;
            }
            if hover_target == 0.0 && self.hover_amount == 0.0 {
                self.hover_index = None;
            }

            if self.hover_prev_index.is_some() || self.hover_prev_amount > 0.0 {
                moving |= step_critically_damped(
                    &mut self.hover_prev_amount,
                    &mut self.hover_prev_vel,
                    0.0,
                    14.0,
                    dt,
                );
                self.hover_prev_amount = self.hover_prev_amount.clamp(0.0, 1.15);
                if self.hover_prev_amount <= 0.0005 && self.hover_prev_vel.abs() < 0.002 {
                    self.hover_prev_index = None;
                    self.hover_prev_amount = 0.0;
                    self.hover_prev_vel = 0.0;
                }
            }
        }

        // 7. 聚焦态切图平滑滑轨：临界阻尼二阶弹簧（omega = 12.0），收敛后释放上一聚焦索引
        if self.focus_prev.is_some()
            || self.focus_switch_t < 1.0
            || self.focus_switch_vel.abs() >= 0.002
        {
            moving |= step_critically_damped(
                &mut self.focus_switch_t,
                &mut self.focus_switch_vel,
                1.0,
                12.0,
                dt,
            );
            self.focus_switch_t = self.focus_switch_t.clamp(0.0, 1.0);
            if self.focus_switch_t >= 0.9995 && self.focus_switch_vel.abs() < 0.002 {
                self.focus_switch_t = 1.0;
                self.focus_switch_vel = 0.0;
                self.focus_prev = None;
            }
        }

        // 8. 3D 展厅远景推镜入场：丝绒临界阻尼二阶弹簧（omega = 10.0）
        if self.enter_t < 1.0 || self.enter_vel.abs() >= 0.002 {
            moving |= step_critically_damped(
                &mut self.enter_t,
                &mut self.enter_vel,
                1.0,
                10.0,
                dt,
            );
            self.enter_t = self.enter_t.clamp(0.0, 1.0);
        }

        // 9. 退出聚焦完全收敛后才清空聚焦锚点，确保退回星环全程一镜到底零硬切
        if self.focus.is_none() {
            if self.zoom <= 0.002 && self.zoom_vel.abs() < 0.005 {
                self.zoom = 0.0;
                self.zoom_vel = 0.0;
                self.focus_anchor = None;
                self.focus_prev = None;
                self.focus_switch_t = 1.0;
                self.focus_switch_vel = 0.0;
            } else if self.focus_anchor.is_some() {
                moving = true;
            }
        }

        moving
    }

    /// 带物理惯性飞轮、柔和磁吸落槽与平滑往返巡展的帧推进（供立体展厅实时交互用）。
    pub fn advance_interactive(&mut self, dt: f32, count: usize, dragging: bool) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return self.is_animating();
        }
        let dt = sanitize_dt(dt);
        let mut moving = false;

        if dragging {
            self.want_settle = false;
        } else {
            self.want_settle = true;
            if self.focus.is_none() {
                let max = count.saturating_sub(1) as f32;
                if self.auto_orbit && count > 1 {
                    // 平滑往返巡展：到达两端时轻柔反向，彻底消除尽头硬跳回 0 的割裂感
                    self.scroll_vel = 0.0;
                    if self.orbit_dir == 0.0 {
                        self.orbit_dir = 1.0;
                    }
                    self.scroll_target += dt * 0.28 * self.orbit_dir;
                    if self.scroll_target >= max {
                        self.scroll_target = max;
                        self.orbit_dir = -1.0;
                    } else if self.scroll_target <= 0.0 {
                        self.scroll_target = 0.0;
                        self.orbit_dir = 1.0;
                    }
                    moving = true;
                } else if count > 0 {
                    // 物理惯性飞轮：解析指数摩擦积分，确保 30Hz / 60Hz / 144Hz 滑行总距离数学相等
                    const FRICTION: f32 = 4.6;
                    if self.scroll_vel.abs() > 0.55 {
                        let decay = (-FRICTION * dt).exp();
                        let travel = self.scroll_vel * (1.0 - decay) / FRICTION;
                        self.scroll_target += travel;
                        self.scroll_vel *= decay;
                        if self.scroll_target < 0.0 || self.scroll_target > max {
                            self.scroll_target = self.scroll_target.clamp(0.0, max.max(0.0));
                            self.scroll_vel *= -0.22;
                        }
                        moving = true;
                    } else {
                        // 柔和磁吸接管期：把余速与当前位置丝滑落槽到最近作品卡片正中
                        let projected = self.scroll_target + self.scroll_vel * 0.12;
                        let nearest = projected.round().clamp(0.0, max.max(0.0));
                        let snap_k = exp_damp(9.5, dt);
                        let vel_decay = (-9.0 * dt).exp();
                        self.scroll_vel *= vel_decay;
                        if self.scroll_vel.abs() < 0.01 {
                            self.scroll_vel = 0.0;
                        }
                        let snapping = Self::approach(&mut self.scroll_target, nearest, snap_k);
                        moving |= snapping || self.scroll_vel.abs() >= 0.01;
                    }
                }
            }
        }

        moving |= self.advance(dt);
        moving
    }

    /// 一体化交互推进：同步更新悬停目标并驱动全部物理弹簧与惯性飞轮。
    pub fn advance_interactive_with_hover(
        &mut self,
        dt: f32,
        count: usize,
        dragging: bool,
        hovered: Option<usize>,
    ) -> bool {
        self.set_hover(hovered);
        self.advance_interactive(dt, count, dragging)
    }

    /// 当前轮播是否有任意物理过渡尚未收敛（用于决定是否持续 `request_repaint()`）。
    pub fn is_animating(&self) -> bool {
        (self.scroll - self.scroll_target).abs() >= 0.0005
            || self.scroll_spring_vel.abs() >= 0.002
            || self.scroll_vel.abs() >= 0.01
            || (self.zoom - self.zoom_target).abs() >= 0.0005
            || self.zoom_vel.abs() >= 0.002
            || self.formation_blend < 0.9995
            || self.formation_vel.abs() >= 0.002
            || (self.look_yaw - self.look_target_yaw).abs() >= 0.0005
            || (self.look_pitch - self.look_target_pitch).abs() >= 0.0005
            || (self.want_settle && (self.lean.abs() >= 0.0005 || self.tilt.abs() >= 0.0005))
            || self.focus_prev.is_some()
            || self.focus_switch_t < 0.9995
            || self.focus_switch_vel.abs() >= 0.002
            || self.enter_t < 0.9995
            || self.enter_vel.abs() >= 0.002
            || (self.focus.is_none() && self.focus_anchor.is_some())
            || self.auto_orbit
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

    /// 按单一阵型计算某张作品的理想 3D 位姿。
    fn formation_tile(&self, formation: Formation, index: usize, count: usize, half: Vec2) -> Tile {
        match formation {
            Formation::Ring => {
                let angle = (index as f32 - self.scroll) * ANGLE_STEP;
                Tile {
                    center: Vec3::new(
                        angle.sin() * RING_RADIUS,
                        0.0,
                        (angle.cos() - 1.0) * RING_RADIUS,
                    ),
                    half,
                    yaw: angle,
                }
            }
            Formation::Helix => {
                let delta = index as f32 - self.scroll;
                let angle = delta * 0.34;
                let radius = 1080.0;
                Tile {
                    center: Vec3::new(
                        angle.sin() * radius,
                        (delta * 56.0).clamp(-155.0, 155.0),
                        (angle.cos() - 1.0) * radius - delta.abs() * 34.0,
                    ),
                    half: half * 0.94,
                    yaw: angle * 0.85,
                }
            }
            Formation::Wall => {
                let cols = if count <= 4 { count.max(1) } else if count <= 9 { 3 } else { 4 };
                let rows = (count + cols - 1) / cols;
                let col = index % cols;
                let row = index / cols;
                let cx = col as f32 - (cols as f32 - 1.0) * 0.5;
                let cy = (rows as f32 - 1.0) * 0.5 - row as f32;
                let angle = cx * 0.17;
                let wall_r = 2100.0;
                Tile {
                    center: Vec3::new(
                        angle.sin() * wall_r,
                        cy * 265.0,
                        (angle.cos() - 1.0) * wall_r * 0.65,
                    ),
                    half: half * 0.84,
                    yaw: angle * 0.72,
                }
            }
        }
    }

    /// 升级版三维布局：支持阵型连续形变、每张画的真实画幅比、失重微浮与平滑弹簧悬停跃起。
    pub fn layout_styled(
        &self,
        count: usize,
        aspects: &[f32],
        time: f64,
        hovered: Option<usize>,
    ) -> Vec<Tile> {
        let blend = self.formation_blend.clamp(0.0, 1.0);
        let focus_t = self.zoom.clamp(0.0, 1.0);
        let face_t = smoothstep(focus_t);
        let visual_focus = self.visual_focus();
        let switch_w = if self.focus_prev.is_some() {
            smoothstep(self.focus_switch_t)
        } else {
            1.0
        };
        (0..count)
            .map(|index| {
                let aspect = aspects.get(index).copied().unwrap_or(1.25).clamp(0.58, 1.85);
                // 保持视觉面积均衡：横图偏宽、竖图偏高，都不失衡
                let base_area = TILE_SIZE.x * TILE_SIZE.y;
                let h = (base_area / aspect).sqrt().clamp(215.0, 315.0);
                let w = (h * aspect).clamp(210.0, 420.0);
                let half = Vec2::new(w * 0.5, h * 0.5);

                let cur = self.formation_tile(self.formation, index, count, half);
                let mut tile = if blend < 0.999 {
                    let prev = self.formation_tile(self.formation_prev, index, count, half);
                    Tile {
                        center: Vec3::new(
                            lerp(prev.center.x, cur.center.x, blend),
                            lerp(prev.center.y, cur.center.y, blend),
                            lerp(prev.center.z, cur.center.z, blend),
                        ),
                        half: Vec2::new(lerp(prev.half.x, cur.half.x, blend), lerp(prev.half.y, cur.half.y, blend)),
                        yaw: lerp(prev.yaw, cur.yaw, blend),
                    }
                } else {
                    cur
                };

                // 轻柔失重漂浮（聚焦时自动收敛至静止，便于细看）
                let float_amp = 6.5 * (1.0 - focus_t);
                tile.center.y += ((time * 1.35 + index as f64 * 1.15).sin() as f32) * float_amp;

                // 悬停跃起：已接入 `set_hover` 时走双槽平滑物理弹簧，否则兼容旧参数即时响应；
                // 随 `1 - focus_t` 衰减，避免退出聚焦首帧发生悬停突跳。
                let hover_raw = if self.hover_driven {
                    self.hover_weight(index)
                } else if hovered == Some(index) && self.focus.is_none() {
                    1.0
                } else {
                    0.0
                };
                let hover_w = hover_raw * (1.0 - focus_t);
                if hover_w > 0.001 {
                    let (sy, cy) = tile.yaw.sin_cos();
                    let pop = 42.0 * hover_w;
                    tile.center.x += sy * pop;
                    tile.center.z += cy * pop;
                    tile.center.y += 8.0 * hover_w;
                    tile.half *= 1.0 + 0.045 * hover_w;
                }

                // 聚焦态及退回过渡期：新聚焦画优雅回正面向观众，刚离开的旧聚焦画同步转回星环弧面
                if focus_t > 0.001 {
                    let yaw_weight = if visual_focus == Some(index) {
                        face_t * switch_w
                    } else if self.focus_prev == Some(index) {
                        face_t * (1.0 - switch_w)
                    } else {
                        0.0
                    };
                    if yaw_weight > 0.0005 {
                        tile.yaw = lerp(tile.yaw, 0.0, yaw_weight);
                    }
                }

                tile
            })
            .collect()
    }

    /// 由动态布局算出带微视差、入场远景推镜与一镜到底推镜/切图滑轨的透视相机。
    pub fn camera_styled(
        &self,
        viewport: Rect,
        count: usize,
        aspects: &[f32],
        time: f64,
        hovered: Option<usize>,
    ) -> Camera {
        let focal = viewport.width().max(600.0) * 1.05;
        let enter_smooth = smoothstep(self.enter_t);
        let enter_rem = 1.0 - enter_smooth;
        let tiles = self.layout_styled(count, aspects, time, hovered);
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_z, mut max_z) = (f32::INFINITY, f32::NEG_INFINITY);
        for tile in &tiles {
            min_x = min_x.min(tile.center.x - tile.half.x);
            max_x = max_x.max(tile.center.x + tile.half.x);
            min_y = min_y.min(tile.center.y - tile.half.y);
            max_y = max_y.max(tile.center.y + tile.half.y);
            min_z = min_z.min(tile.center.z);
            max_z = max_z.max(tile.center.z);
        }
        if !min_x.is_finite() {
            return Camera {
                yaw: self.lean + self.look_yaw,
                pitch: self.tilt + self.look_pitch - 0.08 * enter_rem,
                distance: 1800.0 + 420.0 * enter_rem,
                target: Vec3::new(0.0, 24.0 * enter_rem, 0.0),
                focal,
            };
        }
        let world_w = (max_x - min_x).max(TILE_SIZE.x * 1.5);
        let world_h = (max_y - min_y).max(TILE_SIZE.y * 1.5);
        // 微微上移视线中心（-22），给底部地面星轨与镜面倒影留出呼吸空间
        let centre = Vec3::new(
            (min_x + max_x) * 0.5,
            (min_y + max_y) * 0.5 - 22.0 + 24.0 * enter_rem,
            (min_z + max_z) * 0.5,
        );
        let want_px_w = viewport.width().max(400.0) * 0.80;
        let want_px_h = viewport.height().max(320.0) * 0.68;
        let dist_w = focal * world_w / want_px_w;
        let dist_h = focal * world_h / want_px_h;
        let depth_pad = (max_z - min_z).abs() * 0.38;
        let distance = dist_w.max(dist_h).max(860.0) + depth_pad + 420.0 * enter_rem;

        let browse = Camera {
            yaw: self.lean + self.look_yaw,
            pitch: (self.tilt + self.look_pitch - 0.055 - 0.08 * enter_rem).clamp(-0.30, 0.22),
            distance,
            target: centre,
            focal,
        };
        if self.zoom <= 0.001 {
            return browse;
        }
        let Some(index) = self.visual_focus() else { return browse };
        let Some(tile_next) = tiles.get(index) else { return browse };

        let focused_for = |tile: &Tile| -> Camera {
            // 聚焦推镜：把画略向左移一点，给右侧浮现的玻璃详情卡片让出构图平衡
            let tile_w = tile.half.x * 2.0;
            let tile_h = tile.half.y * 2.0;
            let dist_focus = (focal * tile_w / (viewport.width().max(400.0) * 0.54))
                .max(focal * tile_h / (viewport.height().max(320.0) * 0.72))
                .max(440.0);
            Camera {
                yaw: 0.0,
                pitch: 0.0,
                distance: dist_focus,
                target: Vec3::new(tile.center.x + tile.half.x * 0.42, tile.center.y, tile.center.z),
                focal,
            }
        };

        let focused_next = focused_for(tile_next);
        let focused = if let Some(prev_idx) = self.focus_prev {
            if self.focus_switch_t < 0.999 {
                if let Some(tile_prev) = tiles.get(prev_idx) {
                    let focused_prev = focused_for(tile_prev);
                    let s = smoothstep(self.focus_switch_t);
                    // 聚焦切图中段叠加轻柔拉远呼吸，如摄影机云台优雅扫过两幅画作
                    let arc_pullback = 90.0 * (std::f32::consts::PI * s).sin();
                    Camera {
                        yaw: lerp(focused_prev.yaw, focused_next.yaw, s),
                        pitch: lerp(focused_prev.pitch, focused_next.pitch, s),
                        distance: lerp(focused_prev.distance, focused_next.distance, s) + arc_pullback,
                        target: Vec3::new(
                            lerp(focused_prev.target.x, focused_next.target.x, s),
                            lerp(focused_prev.target.y, focused_next.target.y, s),
                            lerp(focused_prev.target.z, focused_next.target.z, s),
                        ),
                        focal: lerp(focused_prev.focal, focused_next.focal, s),
                    }
                } else {
                    focused_next
                }
            } else {
                focused_next
            }
        } else {
            focused_next
        };

        let t = smoothstep(self.zoom);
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
        let Some(index) = self.visual_focus() else { return browse };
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

#[inline]
fn sanitize_dt(dt: f32) -> f32 {
    if dt.is_finite() { dt.clamp(MIN_DT, MAX_DT) } else { 1.0 / 60.0 }
}

#[inline]
fn exp_damp(lambda: f32, dt: f32) -> f32 {
    1.0 - (-lambda * dt).exp()
}

/// 临界阻尼二阶弹簧精确解析解（严格无过冲、数学级帧率无关）。
///
/// 满足 `x'' + 2*omega*x' + omega^2*(x - target) = 0`。
fn step_critically_damped(
    value: &mut f32,
    velocity: &mut f32,
    target: f32,
    omega: f32,
    dt: f32,
) -> bool {
    let e0 = *value - target;
    if e0.abs() < 0.0005 && velocity.abs() < 0.002 {
        *value = target;
        *velocity = 0.0;
        return false;
    }
    let decay = (-omega * dt).exp();
    let coeff = *velocity + omega * e0;
    let e1 = (e0 + coeff * dt) * decay;
    let v1 = (*velocity - omega * coeff * dt) * decay;
    *value = target + e1;
    *velocity = v1;

    if e1.abs() < 0.0005 && v1.abs() < 0.002 {
        *value = target;
        *velocity = 0.0;
        false
    } else {
        true
    }
}

/// 通用二阶阻尼弹簧（半隐式辛欧拉 + `<= 1/120s` 子步防爆炸），用于带轻弹手感的悬停跃起。
fn step_damped_spring(
    value: &mut f32,
    velocity: &mut f32,
    target: f32,
    stiffness: f32,
    damping: f32,
    dt: f32,
) -> bool {
    if (*value - target).abs() < 0.0005 && velocity.abs() < 0.002 {
        *value = target;
        *velocity = 0.0;
        return false;
    }
    let steps = ((dt / MAX_SPRING_SUBSTEP).ceil() as u32).max(1);
    let sub_dt = dt / steps as f32;
    for _ in 0..steps {
        let accel = (target - *value) * stiffness - *velocity * damping;
        *velocity += accel * sub_dt;
        *value += *velocity * sub_dt;
    }
    if !value.is_finite()
        || !velocity.is_finite()
        || ((*value - target).abs() < 0.0005 && velocity.abs() < 0.002)
    {
        *value = target;
        *velocity = 0.0;
        false
    } else {
        true
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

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

    #[test]
    fn formation_switch_blends_smoothly_and_converges() {
        let mut carousel = Carousel::default();
        carousel.set_formation(Formation::Helix);
        assert_eq!(carousel.formation, Formation::Helix);
        assert_eq!(carousel.formation_blend, 0.0);
        for _ in 0..160 {
            carousel.advance(1.0 / 60.0);
        }
        assert!((carousel.formation_blend - 1.0).abs() < 0.01);
        let helix = carousel.layout_styled(4, &[1.0, 1.5, 1.0, 0.75], 0.0, None);
        assert_eq!(helix.len(), 4);
        assert!((helix[3].center.y - helix[0].center.y).abs() > 30.0, "螺旋星梯应有三维高度错落");
    }

    #[test]
    fn reflection_quad_projects_below_the_original_tile() {
        let camera = Camera::default();
        let tile = Tile { center: Vec3::new(0.0, 0.0, 0.0), half: Vec2::new(120.0, 100.0), yaw: 0.0 };
        let main = tile.screen_quad(&camera, viewport()).unwrap();
        let refl = tile.reflection_quad(&camera, viewport(), FLOOR_Y).unwrap();
        assert!(refl[0].y > main[2].y, "倒影顶边应落在画框底边下方");
        assert!(refl[2].y > refl[0].y, "倒影底边应继续向下延伸");
    }

    #[test]
    fn framerate_independence_between_60hz_and_144hz() {
        // 相同物理时长（0.25s）下，60Hz 与 144Hz 的所有动效轨迹应当严格一致
        let mut c60 = Carousel::default();
        let mut c144 = Carousel::default();
        for c in [&mut c60, &mut c144] {
            c.set_formation(Formation::Helix);
            c.focus_on(3);
            c.set_look(0.8, -0.5);
            c.lean = 0.09;
            c.settle();
        }
        for _ in 0..15 {
            c60.advance(1.0 / 60.0);
        }
        for _ in 0..36 {
            c144.advance(1.0 / 144.0);
        }
        assert!((c60.scroll - c144.scroll).abs() < 0.002, "scroll: {} vs {}", c60.scroll, c144.scroll);
        assert!((c60.zoom - c144.zoom).abs() < 0.002, "zoom: {} vs {}", c60.zoom, c144.zoom);
        assert!(
            (c60.formation_blend - c144.formation_blend).abs() < 0.002,
            "formation_blend: {} vs {}",
            c60.formation_blend,
            c144.formation_blend
        );
        assert!(
            (c60.look_yaw - c144.look_yaw).abs() < 0.002,
            "look_yaw: {} vs {}",
            c60.look_yaw,
            c144.look_yaw
        );
        assert!((c60.lean - c144.lean).abs() < 0.002, "lean: {} vs {}", c60.lean, c144.lean);
    }

    #[test]
    fn flywheel_decelerates_and_magnetically_snaps_to_nearest_card() {
        let mut carousel = Carousel::default();
        // 模拟向左快滑数帧后松手，进入惯性飞轮与磁吸落槽
        for _ in 0..6 {
            carousel.drag_with_dt(Vec2::new(-38.0, 0.0), 8, 1.0 / 60.0);
            carousel.advance_interactive(1.0 / 60.0, 8, true);
        }
        assert!(carousel.scroll_vel > 1.0, "松手前应带有正向角速度: {}", carousel.scroll_vel);

        let mut stopped = false;
        for _ in 0..300 {
            if !carousel.advance_interactive(1.0 / 60.0, 8, false) {
                stopped = true;
                break;
            }
        }
        assert!(stopped, "惯性飞轮松手后应在有限时间内丝滑停稳");
        let nearest = carousel.scroll.round();
        assert!(
            (carousel.scroll - nearest).abs() < 0.002,
            "松手后应柔和磁吸到最近卡片整数位: scroll={}",
            carousel.scroll
        );
        assert!(carousel.lean.abs() < 0.001, "松手后偏转应完全回正: lean={}", carousel.lean);
    }

    #[test]
    fn huge_dt_is_clamped_without_jump_or_nan() {
        let mut carousel = Carousel::default();
        carousel.focus_on(4);
        // 模拟窗口切回时出现极端大帧间隔 5.0s，应被钳位至 0.05s 避免瞬间跳切
        let still_moving = carousel.advance(5.0);
        assert!(still_moving);
        assert!(carousel.scroll.is_finite() && carousel.zoom.is_finite());
        assert!(carousel.zoom < 0.6, "钳位后单帧不应直接瞬移到位: zoom={}", carousel.zoom);
        assert!(carousel.scroll < 2.5, "钳位后单帧不应直接瞬移到位: scroll={}", carousel.scroll);
    }

    #[test]
    fn hover_spring_transitions_smoothly_across_cards() {
        let mut carousel = Carousel::default();
        carousel.set_hover(Some(1));
        carousel.advance(1.0 / 60.0);
        let early = carousel.hover_weight(1);
        assert!(early > 0.0 && early < 0.5, "悬停首帧应平滑起步而非硬跳: {early}");

        for _ in 0..60 {
            carousel.advance(1.0 / 60.0);
        }
        assert!((carousel.hover_weight(1) - 1.0).abs() < 0.05);

        // 切换到卡 2 时，卡 1 应平滑回落而卡 2 同时平滑跃起
        carousel.set_hover(Some(2));
        carousel.advance(1.0 / 60.0);
        assert!(carousel.hover_weight(1) > 0.2, "离开卡 1 应柔和回落而非瞬间清零");
        assert!(carousel.hover_weight(2) > 0.0, "新悬停卡 2 应同步开始跃起");

        for _ in 0..90 {
            carousel.advance(1.0 / 60.0);
        }
        assert!(carousel.hover_weight(1) < 0.01);
        assert!((carousel.hover_weight(2) - 1.0).abs() < 0.01);
    }

    #[test]
    fn auto_orbit_reverses_smoothly_at_ends_instead_of_snapping() {
        let mut carousel = Carousel::default();
        carousel.auto_orbit = true;
        carousel.scroll = 2.95;
        carousel.scroll_target = 2.95;
        for _ in 0..30 {
            carousel.advance_interactive(1.0 / 60.0, 4, false);
        }
        assert!(
            carousel.scroll_target >= 2.0 && carousel.scroll_target <= 3.0,
            "巡展到达末端应柔和折返而不是硬跳回 0: target={}",
            carousel.scroll_target
        );
    }

    #[test]
    fn blur_pulls_camera_out_smoothly_without_snapping_to_browse() {
        let vp = viewport();
        let aspects = [1.2, 1.0, 1.4, 0.8, 1.3, 1.1];
        let mut carousel = Carousel::default();
        let browse_baseline = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);

        carousel.focus_on(2);
        for _ in 0..180 {
            carousel.advance(1.0 / 60.0);
        }
        assert!((carousel.zoom - 1.0).abs() < 0.005);
        assert_eq!(carousel.visual_focus(), Some(2));
        assert!(carousel.is_focusing_or_exiting());
        let focused_cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
        assert!(
            focused_cam.distance < browse_baseline.distance * 0.65,
            "聚焦稳态应明显近于总览: focused={}, browse={}",
            focused_cam.distance,
            browse_baseline.distance
        );

        // 调用 blur()：视觉锚点必须保留，首帧距离绝对不能瞬间跳回 browse！
        carousel.blur();
        assert_eq!(carousel.focus, None);
        assert_eq!(carousel.visual_focus(), Some(2));
        assert!(carousel.is_focusing_or_exiting());
        assert!(carousel.is_animating());

        let mut prev_dist = focused_cam.distance;
        let mut max_frame_jump = 0.0_f32;
        for frame in 0..180 {
            let moving = carousel.advance(1.0 / 60.0);
            let cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
            let jump = (cam.distance - prev_dist).abs();
            max_frame_jump = max_frame_jump.max(jump);
            if frame == 0 {
                assert!(
                    jump < 60.0,
                    "blur 后首帧相机不能瞬间跳回 browse: prev={prev_dist}, now={}, jump={jump}",
                    cam.distance
                );
                assert!(
                    cam.distance < browse_baseline.distance * 0.75,
                    "blur 后首帧仍应靠近聚焦位置: dist={}, browse={}",
                    cam.distance,
                    browse_baseline.distance
                );
            }
            assert!(
                cam.distance >= prev_dist - 0.5,
                "退出聚焦拉出期间距离应单调拉远: frame={frame}, prev={prev_dist}, now={}",
                cam.distance
            );
            prev_dist = cam.distance;
            if !moving {
                break;
            }
        }

        // 收敛后彻底回到 browse 并释放 focus_anchor
        assert_eq!(carousel.zoom, 0.0);
        assert_eq!(carousel.visual_focus(), None);
        assert!(!carousel.is_focusing_or_exiting());
        assert!(!carousel.is_animating());
        assert!(
            max_frame_jump < (browse_baseline.distance - focused_cam.distance) * 0.18,
            "单帧距离变化应远小于总拉出行程，避免硬切感: max_jump={max_frame_jump}"
        );
    }

    #[test]
    fn focused_step_glides_camera_and_tile_yaws_smoothly_without_jump() {
        let vp = viewport();
        let aspects = [1.2, 1.3, 1.0, 1.5, 0.9, 1.2];
        let mut carousel = Carousel::default();
        carousel.focus_on(2);
        for _ in 0..180 {
            carousel.advance(1.0 / 60.0);
        }
        let cam_before = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
        let tiles_before = carousel.layout_styled(aspects.len(), &aspects, 0.0, None);
        assert!(tiles_before[2].yaw.abs() < 0.005, "旧聚焦画应端正面朝镜头");

        // 聚焦态切到下一张
        carousel.step(1, aspects.len());
        assert_eq!(carousel.focus, Some(3));
        assert_eq!(carousel.focus_prev(), Some(2));
        assert!((carousel.focus_switch_progress() - 0.0).abs() < 1e-5);
        assert_eq!(carousel.focus_switch_dir(), 1.0);
        assert!(carousel.is_animating());

        // 切图触发瞬间（第 0 帧）相机必须与上一帧完全连续，零阶跃！
        let cam_at_zero = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
        let init_target_delta = ((cam_at_zero.target.x - cam_before.target.x).powi(2)
            + (cam_at_zero.target.y - cam_before.target.y).powi(2)
            + (cam_at_zero.target.z - cam_before.target.z).powi(2))
        .sqrt();
        assert!(
            init_target_delta < 0.01 && (cam_at_zero.distance - cam_before.distance).abs() < 0.01,
            "聚焦切图触发瞬间相机不得阶跃: target_delta={init_target_delta}, dist_delta={}",
            (cam_at_zero.distance - cam_before.distance).abs()
        );

        let mut prev_t = carousel.focus_switch_progress();
        let mut prev_cam = cam_at_zero;
        let mut peak_dist = cam_at_zero.distance;
        for frame in 0..160 {
            carousel.advance(1.0 / 60.0);
            let cur_t = carousel.focus_switch_progress();
            assert!(cur_t >= prev_t - 1e-5, "focus_switch_t 应单调推进: frame={frame}, prev={prev_t}, cur={cur_t}");
            prev_t = cur_t;

            let cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
            let step_target = ((cam.target.x - prev_cam.target.x).powi(2)
                + (cam.target.y - prev_cam.target.y).powi(2)
                + (cam.target.z - prev_cam.target.z).powi(2))
            .sqrt();
            assert!(
                step_target < 45.0,
                "切图滑轨逐帧相机目标位姿必须平滑连续: frame={frame}, step_target={step_target}"
            );
            peak_dist = peak_dist.max(cam.distance);
            prev_cam = cam;
        }

        // 中段应出现轻柔拉远云台呼吸，收敛后释放 focus_prev 且新画回正、旧画转回星环
        assert!(
            peak_dist > cam_before.distance + 40.0,
            "切图中段应叠加轻柔云台拉远呼吸: before={}, peak={peak_dist}",
            cam_before.distance
        );
        assert_eq!(carousel.focus_prev(), None);
        assert!((carousel.focus_switch_progress() - 1.0).abs() < 1e-4);
        let tiles_after = carousel.layout_styled(aspects.len(), &aspects, 0.0, None);
        assert!(tiles_after[3].yaw.abs() < 0.005, "新聚焦画收敛后应正对观众: {}", tiles_after[3].yaw);
        assert!(tiles_after[2].yaw.abs() > 0.05, "离开的旧画应转回星环弧面: {}", tiles_after[2].yaw);
    }

    #[test]
    fn trigger_enter_pushes_camera_in_and_panel_alpha_is_smooth() {
        let vp = viewport();
        let aspects = [1.2, 1.0, 1.3, 1.1];
        let mut carousel = Carousel::default();
        let settled_cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);

        carousel.trigger_enter();
        assert_eq!(carousel.enter_alpha(), 0.0);
        assert!(carousel.is_animating());
        let start_cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
        assert!(
            start_cam.distance > settled_cam.distance + 380.0,
            "入场首帧应从远景推近: start={}, settled={}",
            start_cam.distance,
            settled_cam.distance
        );
        assert!(
            start_cam.pitch < settled_cam.pitch - 0.05,
            "入场首帧应略高俯视切入: start={}, settled={}",
            start_cam.pitch,
            settled_cam.pitch
        );

        let mut prev_dist = start_cam.distance;
        let mut prev_alpha = 0.0_f32;
        for _ in 0..180 {
            carousel.advance(1.0 / 60.0);
            let cam = carousel.camera_styled(vp, aspects.len(), &aspects, 0.0, None);
            let alpha = carousel.enter_alpha();
            assert!(cam.distance <= prev_dist + 0.05, "入场推镜距离应单调收近");
            assert!(alpha >= prev_alpha - 1e-5, "enter_alpha 应单调递增");
            prev_dist = cam.distance;
            prev_alpha = alpha;
        }
        assert!((carousel.enter_alpha() - 1.0).abs() < 1e-4);
        assert!((prev_dist - settled_cam.distance).abs() < 1.0);

        // 验证 focus_panel_alpha() 在推镜进入与退出期间单调平滑
        assert_eq!(carousel.focus_panel_alpha(), 0.0);
        carousel.focus_on(1);
        let mut prev_panel = 0.0_f32;
        for _ in 0..160 {
            carousel.advance(1.0 / 60.0);
            let a = carousel.focus_panel_alpha();
            assert!(a >= prev_panel - 1e-5, "推镜进入时 panel alpha 应单调递增: {prev_panel} -> {a}");
            prev_panel = a;
        }
        assert!((carousel.focus_panel_alpha() - 1.0).abs() < 1e-4);

        carousel.blur();
        let mut prev_panel = carousel.focus_panel_alpha();
        assert!(prev_panel > 0.99, "blur 瞬间 panel alpha 必须平滑起步而非硬归零");
        for _ in 0..160 {
            carousel.advance(1.0 / 60.0);
            let a = carousel.focus_panel_alpha();
            assert!(a <= prev_panel + 1e-5, "退回星环时 panel alpha 应单调递减: {prev_panel} -> {a}");
            prev_panel = a;
        }
        assert_eq!(carousel.focus_panel_alpha(), 0.0);
    }

    #[test]
    fn set_formation_while_focused_preserves_smooth_pullout() {
        let mut carousel = Carousel::default();
        carousel.focus_on(2);
        for _ in 0..150 {
            carousel.advance(1.0 / 60.0);
        }
        carousel.set_formation(Formation::Helix);
        assert_eq!(carousel.focus, None);
        assert_eq!(carousel.visual_focus(), Some(2), "聚焦态切换阵型应优雅拉出而非硬清锚点");
        assert!(carousel.is_focusing_or_exiting());
    }
}
