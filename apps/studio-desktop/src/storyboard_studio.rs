//! 月光液态玻璃风格「导演分镜台」独立桌面端 UI 模块。
//!
//! 职责边界：
//! - 100% 镜像 `crates/studio-core/src/storyboard_service.rs` 的结构体与 JSON 字段契约；
//! - 零外部网络请求、零文件 I/O，通过纯输出动作枚举 [`StoryboardAction`] 与宿主通信；
//! - 遵循 `crate::theme` 月光液态玻璃视觉体系（深靛夜空、白色磨砂、珠光细边、顶部内高光与边缘折射）。

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2, pos2, vec2,
};
use serde::{Deserialize, Serialize};

use crate::theme;

// ─────────────────────────────── Core JSON 契约镜像类型 ───────────────────────────────

/// 分镜镜头类型（与 `studio-core/src/storyboard_service.rs` 100% 同名同 JSON 字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoryboardShotKind {
    HtmlTitle,
    ImageKenBurns,
    AiVideo,
    HtmlOutro,
}

impl StoryboardShotKind {
    pub const ALL: [Self; 4] = [
        Self::HtmlTitle,
        Self::ImageKenBurns,
        Self::AiVideo,
        Self::HtmlOutro,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::HtmlTitle => "HTML片头",
            Self::ImageKenBurns => "静帧运镜",
            Self::AiVideo => "AI动态",
            Self::HtmlOutro => "HTML片尾",
        }
    }

    pub const fn accent_color(self) -> Color32 {
        match self {
            Self::HtmlTitle => theme::LAVENDER,
            Self::ImageKenBurns => theme::ACCENT,
            Self::AiVideo => theme::OK,
            Self::HtmlOutro => theme::WARN,
        }
    }
}

/// 单个分镜镜头模型（与 `studio-core/src/storyboard_service.rs` 100% 同名同 camelCase 字段）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardShot {
    pub id: String,
    pub index: usize,
    pub title: String,
    pub kind: StoryboardShotKind,
    pub visual_prompt: String,
    pub narration: String,
    pub duration_ms: u64,
    /// "zoom-in" | "zoom-out" | "pan-left" | "pan-right" | "none"
    pub ken_burns: String,
    /// "fade" | "dissolve" | "smoothleft" | "wipeleft" | "none"
    pub transition: String,
    #[serde(default)]
    pub html_template_id: Option<String>,
    #[serde(default)]
    pub gallery_job_id: Option<String>,
    #[serde(default)]
    pub gallery_asset_id: Option<String>,
    /// "planned" | "asset_ready" | "assembled"
    #[serde(default)]
    pub status: String,
}

/// 完整分镜工程模型（与 `studio-core/src/storyboard_service.rs` 100% 同名同 camelCase 字段）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardProject {
    pub id: String,
    pub title: String,
    pub script: String,
    pub style_preset: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub bgm_template_id: Option<String>,
    pub shots: Vec<StoryboardShot>,
    #[serde(default)]
    pub linked_video_project_id: Option<String>,
    #[serde(default)]
    pub linked_midi_project_id: Option<String>,
    pub total_duration_ms: u64,
    pub created_at: String,
    pub updated_at: String,
}

/// 宿主传入的图库缩略图候选项，用于分镜画面绑定网格。
#[derive(Clone, Copy)]
pub struct StoryboardGalleryChoice<'a> {
    pub job_id: &'a str,
    pub asset_id: &'a str,
    pub label: &'a str,
    pub texture: Option<&'a egui::TextureHandle>,
}

// ─────────────────────────────── 动作枚举与预设定义 ───────────────────────────────

/// 导演分镜台输出给宿主的交互动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoryboardAction {
    RefreshList,
    CreateFromScript {
        title: String,
        script: String,
        style_preset: String,
        bgm_template_id: Option<String>,
        target_shots: usize,
        width: u32,
        height: u32,
        fps: u32,
    },
    SelectProject {
        id: String,
    },
    SaveProject {
        project: StoryboardProject,
    },
    BindShotAsset {
        storyboard_id: String,
        shot_id: String,
        job_id: String,
        asset_id: String,
    },
    AssembleToVideo {
        storyboard_id: String,
    },
    DeleteProject {
        storyboard_id: String,
    },
    OpenLinkedVideo {
        video_project_id: String,
    },
    OpenLinkedMidi {
        midi_project_id: String,
    },
}

/// 新建剧本画幅比例选项。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StoryboardAspect {
    #[default]
    Landscape16x9,
    Portrait9x16,
    Square1x1,
}

impl StoryboardAspect {
    pub const ALL: [Self; 3] = [Self::Landscape16x9, Self::Portrait9x16, Self::Square1x1];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Landscape16x9 => "16:9 横屏",
            Self::Portrait9x16 => "9:16 竖屏",
            Self::Square1x1 => "1:1 方屏",
        }
    }

    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Landscape16x9 => (1280, 720),
            Self::Portrait9x16 => (720, 1280),
            Self::Square1x1 => (1080, 1080),
        }
    }
}

/// 视觉风格芯片定义（与 `storyboard_service::resolve_style_profile` 对应）。
pub const STYLE_PRESETS: [(&str, &str); 4] = [
    ("moonlight_cinema", "月光电影"),
    ("cyber_pulse", "赛博脉冲"),
    ("film_orange", "青橙胶片"),
    ("vintage_film", "复古胶卷"),
];

/// 原创配乐芯片定义（与 `midi_service::BUILTIN_TEMPLATES` 对应，含无配乐）。
pub const BGM_PRESETS: [(Option<&str>, &str); 5] = [
    (Some("moonlight_nocturne"), "月影夜曲"),
    (Some("starlight_waltz"), "星环漫步"),
    (Some("cyber_pulse"), "赛博脉冲"),
    (Some("dawn_overture"), "晨曦序曲"),
    (None, "无配乐"),
];

/// 静帧运镜芯片定义（与 `storyboard_service::normalize_ken_burns` 对应）。
pub const KEN_BURNS_OPTIONS: [(&str, &str); 5] = [
    ("zoom-in", "推近"),
    ("zoom-out", "拉远"),
    ("pan-left", "左移"),
    ("pan-right", "右移"),
    ("none", "静止"),
];

/// 转场芯片定义（与 `storyboard_service::normalize_transition` 对应）。
pub const TRANSITION_OPTIONS: [(&str, &str); 5] = [
    ("fade", "淡入"),
    ("dissolve", "叠化"),
    ("smoothleft", "滑入"),
    ("wipeleft", "擦除"),
    ("none", "直切"),
];

/// 空态欢迎卡内置示例剧本。
#[derive(Clone, Copy, Debug)]
pub struct StoryboardSamplePreset {
    pub name: &'static str,
    pub subtitle: &'static str,
    pub title: &'static str,
    pub script: &'static str,
    pub style_preset: &'static str,
    pub bgm_template_id: Option<&'static str>,
    pub target_shots: usize,
    pub aspect: StoryboardAspect,
}

pub const SAMPLE_SCRIPT_PRESETS: [StoryboardSamplePreset; 3] = [
    StoryboardSamplePreset {
        name: "产品发布宣传片",
        subtitle: "青橙电影感 · 晨曦序曲 · 16:9 横屏",
        title: "流光桌面创作舱 · 年度发布",
        script: "清晨第一缕光穿过工作室落地窗，桌面上的创作仪器缓缓苏醒。轻触磨砂琉璃面板，灵感瞬间化作清晰画幅与立体光影。从分镜构思到成片剪辑，每一步都如丝绸般顺滑自然。把繁琐留给引擎，把时间还给真正热爱的表达。流光创作舱，现已为你点亮全新视界。",
        style_preset: "film_orange",
        bgm_template_id: Some("dawn_overture"),
        target_shots: 5,
        aspect: StoryboardAspect::Landscape16x9,
    },
    StoryboardSamplePreset {
        name: "月夜古风诗意短片",
        subtitle: "月光电影感 · 月影夜曲 · 16:9 横屏",
        title: "竹影清宵 · 月下书房纪",
        script: "银月悄然攀上青瓦飞檐，微风拂动庭前修竹。轩窗之内一盏温灯独明，案头宣纸正待落墨。星尘似轻蝶掠过砚台水波，映出远山淡淡青黛。夜色虽深，笔下山河却在静谧处缓缓生辉。谨以今宵清辉，赠与所有守望星河的旅人。",
        style_preset: "moonlight_cinema",
        bgm_template_id: Some("moonlight_nocturne"),
        target_shots: 5,
        aspect: StoryboardAspect::Landscape16x9,
    },
    StoryboardSamplePreset {
        name: "赛博科技快剪",
        subtitle: "赛博脉冲 · 电子节拍 · 9:16 竖屏",
        title: "霓虹雨夜 · 瞬光穿越",
        script: "午夜细雨浸润整座未来之城，全息霓虹在积水路面折射出青紫辉光。高速列车在楼宇之间疾驰穿梭，划破雾气与数据流光。镜头极速拉近，义眼微光锁定前方跃动的能量核心。鼓点轰鸣，霓虹风暴在夜空瞬间绽放。下一秒，跃入属于你的未来频段。",
        style_preset: "cyber_pulse",
        bgm_template_id: Some("cyber_pulse"),
        target_shots: 6,
        aspect: StoryboardAspect::Portrait9x16,
    },
];

// ─────────────────────────────── 中文显示映射 ───────────────────────────────

pub fn style_display_label(slug: &str) -> &'static str {
    let key = slug.trim().to_ascii_lowercase().replace('-', "_");
    match key.as_str() {
        "moonlight_cinema" | "moonlight" => "月光电影",
        "cyber_pulse" | "cyber" => "赛博脉冲",
        "film_orange" | "film_vlog" | "cinematic" => "青橙胶片",
        "vintage_film" | "vintage_archive" | "vintage" => "复古胶卷",
        "monochrome_art" | "monochrome" | "bw" => "黑白影调",
        _ => "月光电影",
    }
}

pub fn bgm_display_label(template_id: Option<&str>) -> &'static str {
    match template_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some("moonlight_nocturne") => "月影夜曲",
        Some("starlight_waltz") => "星环漫步",
        Some("cyber_pulse") => "赛博脉冲",
        Some("dawn_overture") => "晨曦序曲",
        Some(_) => "自定义配乐",
        None => "无配乐",
    }
}

pub fn ken_burns_display_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "zoom-in" | "zoomin" => "推近",
        "zoom-out" | "zoomout" => "拉远",
        "pan-left" | "panleft" => "左移",
        "pan-right" | "panright" => "右移",
        _ => "静止",
    }
}

pub fn transition_display_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace(['_', '-'], "").as_str() {
        "fade" => "淡入",
        "dissolve" => "叠化",
        "smoothleft" => "滑入",
        "wipeleft" => "擦除",
        _ => "直切",
    }
}

pub fn shot_status_badge(status: &str) -> (&'static str, Color32) {
    match status.trim() {
        "assembled" => ("已装配", theme::OK),
        "asset_ready" => ("已就绪", theme::ACCENT),
        _ => ("待配图", theme::WARN),
    }
}

/// 将毫秒时长格式化为简洁中文时长（如 `3.5 秒`、`1 分 12 秒`）。
pub fn format_duration_cn(duration_ms: u64) -> String {
    let total_tenths = (duration_ms.saturating_add(50)) / 100;
    let total_secs = total_tenths / 10;
    let tenths = total_tenths % 10;
    if total_secs >= 60 {
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins} 分 {secs:02} 秒")
    } else if tenths == 0 {
        format!("{total_secs} 秒")
    } else {
        format!("{total_secs}.{tenths} 秒")
    }
}

fn recompute_project_metrics(project: &mut StoryboardProject) {
    for (idx, shot) in project.shots.iter_mut().enumerate() {
        shot.index = idx;
    }
    project.total_duration_ms = project
        .shots
        .iter()
        .fold(0u64, |acc, s| acc.saturating_add(s.duration_ms));
}

// ─────────────────────────────── 页面持久化状态 ───────────────────────────────

/// 导演分镜台前端持久化状态。
#[derive(Clone, Debug)]
pub struct StoryboardStudioState {
    pub draft_title: String,
    pub draft_script: String,
    pub draft_style: String,
    pub draft_bgm: Option<String>,
    pub draft_target_shots: usize,
    pub draft_aspect: StoryboardAspect,
    pub projects: Vec<StoryboardProject>,
    pub selected_id: Option<String>,
    pub editing: Option<StoryboardProject>,
    pub dirty: bool,
    pub binding_shot_id: Option<String>,
    pub busy: bool,
    pub status_banner: String,
    confirm_delete_id: Option<String>,
    next_local_shot_seq: u64,
}

impl Default for StoryboardStudioState {
    fn default() -> Self {
        Self {
            draft_title: String::new(),
            draft_script: String::new(),
            draft_style: "moonlight_cinema".to_owned(),
            draft_bgm: Some("moonlight_nocturne".to_owned()),
            draft_target_shots: 5,
            draft_aspect: StoryboardAspect::Landscape16x9,
            projects: Vec::new(),
            selected_id: None,
            editing: None,
            dirty: false,
            binding_shot_id: None,
            busy: false,
            status_banner: String::new(),
            confirm_delete_id: None,
            next_local_shot_seq: 1,
        }
    }
}

impl StoryboardStudioState {
    /// 同步后端返回的分镜工程列表，保留当前选中项并避免覆盖未保存的本地编辑。
    pub fn sync_projects(&mut self, projects: Vec<StoryboardProject>) {
        self.projects = projects;
        if let Some(selected_id) = self.selected_id.clone() {
            if let Some(found) = self.projects.iter().find(|p| p.id == selected_id).cloned() {
                let should_refresh = !self.dirty
                    || self
                        .editing
                        .as_ref()
                        .is_none_or(|cur| cur.id != selected_id);
                if should_refresh {
                    self.editing = Some(found);
                    self.dirty = false;
                }
            } else {
                self.selected_id = None;
                self.editing = None;
                self.dirty = false;
                self.binding_shot_id = None;
            }
        }
        if let Some(confirm_id) = self.confirm_delete_id.as_deref() {
            if !self.projects.iter().any(|p| p.id == confirm_id) {
                self.confirm_delete_id = None;
            }
        }
        self.prune_binding_shot();
    }

    /// 应用后端刚创建、保存、绑图或装配完成的最新分镜工程快照。
    pub fn apply_saved(&mut self, project: StoryboardProject) {
        if let Some(slot) = self.projects.iter_mut().find(|p| p.id == project.id) {
            *slot = project.clone();
        } else {
            self.projects.insert(0, project.clone());
        }
        self.selected_id = Some(project.id.clone());
        self.editing = Some(project);
        self.dirty = false;
        self.busy = false;
        self.confirm_delete_id = None;
        self.prune_binding_shot();
    }

    /// 切换回起草新剧本视图。
    pub fn start_new_draft(&mut self) {
        self.selected_id = None;
        self.editing = None;
        self.dirty = false;
        self.binding_shot_id = None;
        self.confirm_delete_id = None;
    }

    /// 一键填入内置示例剧本（索引 `0..SAMPLE_SCRIPT_PRESETS.len()`）。
    pub fn apply_sample_preset(&mut self, index: usize) -> bool {
        let Some(preset) = SAMPLE_SCRIPT_PRESETS.get(index) else {
            return false;
        };
        self.draft_title = preset.title.to_owned();
        self.draft_script = preset.script.to_owned();
        self.draft_style = preset.style_preset.to_owned();
        self.draft_bgm = preset.bgm_template_id.map(str::to_owned);
        self.draft_target_shots = preset.target_shots;
        self.draft_aspect = preset.aspect;
        self.status_banner = format!(
            "已填入示例剧本「{}」，点击左侧「智能拆镜生成」即可自动拆镜。",
            preset.name
        );
        true
    }

    /// 从当前已同步列表中本地乐观切换选中的工程。
    pub fn select_local(&mut self, project_id: &str) -> bool {
        let Some(found) = self.projects.iter().find(|p| p.id == project_id).cloned() else {
            return false;
        };
        self.selected_id = Some(found.id.clone());
        self.editing = Some(found);
        self.dirty = false;
        self.binding_shot_id = None;
        self.confirm_delete_id = None;
        true
    }

    fn allocate_local_shot(&mut self, index: usize) -> StoryboardShot {
        let seq = self.next_local_shot_seq;
        self.next_local_shot_seq = self.next_local_shot_seq.saturating_add(1);
        StoryboardShot {
            id: format!("shot-local-{seq}"),
            index,
            title: format!("第 {} 镜 · 新增画面", index + 1),
            kind: StoryboardShotKind::ImageKenBurns,
            visual_prompt: String::new(),
            narration: String::new(),
            duration_ms: 3500,
            ken_burns: "zoom-in".to_owned(),
            transition: "dissolve".to_owned(),
            html_template_id: None,
            gallery_job_id: None,
            gallery_asset_id: None,
            status: "planned".to_owned(),
        }
    }

    fn prune_binding_shot(&mut self) {
        if let Some(bound_id) = self.binding_shot_id.as_deref() {
            let exists = self
                .editing
                .as_ref()
                .is_some_and(|proj| proj.shots.iter().any(|s| s.id == bound_id));
            if !exists {
                self.binding_shot_id = None;
            }
        }
    }
}

// ─────────────────────────────── 主入口渲染 ───────────────────────────────

/// 渲染「导演分镜台」完整页面，返回本帧触发的动作列表。
pub fn draw_storyboard_studio(
    ui: &mut egui::Ui,
    state: &mut StoryboardStudioState,
    gallery: &[StoryboardGalleryChoice<'_>],
) -> Vec<StoryboardAction> {
    let mut actions = Vec::new();

    // 1. 顶栏操作条
    draw_top_bar(ui, state, &mut actions);
    ui.add_space(theme::space::S);

    // 2. 可选状态反馈横幅
    if !state.status_banner.trim().is_empty() {
        draw_status_banner(ui, state);
        ui.add_space(theme::space::S);
    }

    // 3. 主体左右双栏（左侧 ~268px 工程列表 + 起草表单，右侧自适应主舞台）
    let avail = ui.available_size();
    let total_w = avail.x.max(540.0);
    let total_h = avail.y.max(360.0);
    let gap = theme::space::M;
    let sidebar_w = (total_w * 0.27).clamp(248.0, 286.0);
    let stage_w = (total_w - sidebar_w - gap).max(260.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // 左侧栏：独立纵向滚动
        ui.allocate_ui_with_layout(
            vec2(sidebar_w, total_h),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("storyboard_left_sidebar")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        draw_project_list_card(ui, state, &mut actions);
                        ui.add_space(theme::space::M);
                        draw_script_composer_card(ui, state, &mut actions);
                        ui.add_space(theme::space::M);
                    });
            },
        );

        // 右侧主舞台：独立纵向滚动
        ui.allocate_ui_with_layout(
            vec2(stage_w, total_h),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("storyboard_main_stage")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if state.editing.is_some() {
                            draw_active_storyboard_stage(ui, state, gallery, &mut actions);
                        } else {
                            draw_empty_welcome_stage(ui, state);
                        }
                        ui.add_space(theme::space::L);
                    });
            },
        );
    });

    actions
}

// ─────────────────────────────── 顶栏与反馈条 ───────────────────────────────

fn draw_top_bar(
    ui: &mut egui::Ui,
    state: &mut StoryboardStudioState,
    actions: &mut Vec<StoryboardAction>,
) {
    let has_editing = state.editing.is_some();
    let inner = theme::glass_card()
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                // 左侧标题与副标题
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let (star_rect, _) =
                            ui.allocate_exact_size(vec2(18.0, 22.0), Sense::hover());
                        theme::sparkle(ui.painter(), star_rect.center(), 7.5, theme::LAVENDER);
                        ui.label(
                            RichText::new("导演分镜台")
                                .size(theme::text::DISPLAY)
                                .color(theme::INK),
                        );
                        if state.dirty && has_editing {
                            ui.add_space(theme::space::XS);
                            paint_badge(ui, "有未保存修改", theme::WARN);
                        }
                        if state.busy {
                            ui.add_space(theme::space::XS);
                            paint_badge(ui, "处理中…", theme::PENDING);
                        }
                    });
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "一句话剧本自动拆镜、绑定图库画面、一键合成视频与原创配乐",
                        )
                        .size(theme::text::CAPTION)
                        .color(theme::FAINT),
                    );
                });

                // 右侧操作按钮组
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = theme::space::S;

                    // 流光主按钮：一键装配成片
                    let assemble_enabled = has_editing && !state.busy;
                    let assemble_resp = theme::primary_button(
                        ui,
                        if state.busy {
                            "正在装配…"
                        } else {
                            "一键装配成片"
                        },
                        assemble_enabled,
                        vec2(138.0, 36.0),
                    );
                    if assemble_enabled {
                        let angle = (ui.ctx().input(|i| i.time) as f32 * 0.55)
                            .rem_euclid(std::f32::consts::TAU);
                        let sheen_strength = if assemble_resp.hovered() { 0.9 } else { 0.35 };
                        theme::edge_sheen(
                            ui.painter(),
                            assemble_resp.rect.shrink(0.6),
                            theme::RADIUS_SMALL,
                            angle,
                            sheen_strength,
                        );
                    }
                    if assemble_resp.clicked() && assemble_enabled {
                        if let Some(project) = state.editing.clone() {
                            if state.dirty {
                                actions.push(StoryboardAction::SaveProject {
                                    project: project.clone(),
                                });
                            }
                            actions.push(StoryboardAction::AssembleToVideo {
                                storyboard_id: project.id,
                            });
                        }
                    }

                    // 保存分镜
                    let save_enabled = has_editing && !state.busy;
                    let save_resp = glass_action_button(
                        ui,
                        if state.dirty {
                            "保存分镜 *"
                        } else {
                            "保存分镜"
                        },
                        save_enabled,
                        state.dirty,
                        vec2(96.0, 34.0),
                    );
                    if save_resp.clicked() && save_enabled {
                        if let Some(project) = state.editing.clone() {
                            actions.push(StoryboardAction::SaveProject { project });
                        }
                    }

                    // 刷新列表
                    let refresh_resp = glass_action_button(
                        ui,
                        "刷新列表",
                        !state.busy,
                        false,
                        vec2(86.0, 34.0),
                    );
                    if refresh_resp.clicked() && !state.busy {
                        actions.push(StoryboardAction::RefreshList);
                    }

                    // 新建剧本
                    let new_resp = glass_action_button(
                        ui,
                        "新建剧本",
                        true,
                        !has_editing,
                        vec2(86.0, 34.0),
                    );
                    if new_resp.clicked() {
                        state.start_new_draft();
                    }
                });
            });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn draw_status_banner(ui: &mut egui::Ui, state: &mut StoryboardStudioState) {
    let is_err = state.status_banner.contains("失败") || state.status_banner.contains("错误");
    let tone = if is_err { theme::ERR } else { theme::OK };
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            tone.r() / 5,
            tone.g() / 5,
            tone.b() / 5,
            150,
        ))
        .corner_radius(CornerRadius::same(theme::RADIUS_SMALL))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 120),
        ))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot_rect, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 3.5, tone);
                ui.label(
                    RichText::new(&state.status_banner)
                        .size(theme::text::CAPTION)
                        .color(theme::INK),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if subtle_text_button(ui, "收起", theme::FAINT).clicked() {
                        state.status_banner.clear();
                    }
                });
            });
        });
}

// ─────────────────────────────── 左侧栏：已有工程与起草剧本 ───────────────────────────────

fn draw_project_list_card(
    ui: &mut egui::Ui,
    state: &mut StoryboardStudioState,
    actions: &mut Vec<StoryboardAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("已有分镜工程")
                        .size(theme::text::SUBTITLE)
                        .color(theme::INK),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    paint_badge(
                        ui,
                        &format!("{} 项", state.projects.len()),
                        theme::ACCENT,
                    );
                });
            });
            ui.add_space(theme::space::S);

            if state.projects.is_empty() {
                theme::glass_sunken().show(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "暂无分镜工程。可在下方快速起草剧本，或点击右侧示例剧本一键填入。",
                        )
                        .size(theme::text::CAPTION)
                        .color(theme::FAINT),
                    );
                });
                return;
            }

            let snapshot = state.projects.clone();
            let mut select_target: Option<String> = None;
            let mut delete_target: Option<String> = None;
            let mut arm_delete: Option<String> = None;

            for proj in &snapshot {
                let is_selected = state.selected_id.as_deref() == Some(proj.id.as_str());
                let is_confirming = state.confirm_delete_id.as_deref() == Some(proj.id.as_str());
                let assembled = proj.linked_video_project_id.is_some();

                let fill = if is_selected {
                    Color32::from_rgba_unmultiplied(120, 128, 240, 74)
                } else {
                    theme::GLASS_LO
                };
                let stroke = if is_selected {
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(220, 216, 255, 165))
                } else {
                    Stroke::new(1.0_f32, theme::EDGE)
                };

                let row_resp = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(CornerRadius::same(theme::RADIUS_SMALL))
                    .stroke(stroke)
                    .inner_margin(Margin::symmetric(10, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let del_label = if is_confirming { "确认删除" } else { "删除" };
                                let del_color = if is_confirming {
                                    theme::ERR
                                } else {
                                    theme::FAINT
                                };
                                if subtle_text_button(ui, del_label, del_color).clicked() {
                                    if is_confirming {
                                        delete_target = Some(proj.id.clone());
                                    } else {
                                        arm_delete = Some(proj.id.clone());
                                    }
                                }

                                ui.with_layout(
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_max_width(ui.available_width().max(1.0));
                                        let title_resp = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&proj.title)
                                                        .size(theme::text::BODY)
                                                        .color(if is_selected {
                                                            theme::INK
                                                        } else {
                                                            theme::DIM
                                                        }),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_text(&proj.title);
                                        if title_resp.hovered() {
                                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                        }
                                        if title_resp.clicked() {
                                            select_target = Some(proj.id.clone());
                                        }
                                    },
                                );
                            },
                        );

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            ui.label(
                                RichText::new(format!(
                                    "{} 镜 · {}",
                                    proj.shots.len(),
                                    format_duration_cn(proj.total_duration_ms)
                                ))
                                .size(theme::text::MICRO)
                                .color(theme::FAINT),
                            );
                            paint_mini_tag(
                                ui,
                                style_display_label(&proj.style_preset),
                                theme::LAVENDER,
                            );
                            if assembled {
                                paint_mini_tag(ui, "已装配", theme::OK);
                            }
                        });
                    });

                // 选中项左侧发光指示条
                if is_selected {
                    let r = row_resp.response.rect;
                    ui.painter().rect_filled(
                        Rect::from_min_size(
                            pos2(r.left() + 1.0, r.top() + 8.0),
                            vec2(3.0, (r.height() - 16.0).max(4.0)),
                        ),
                        CornerRadius::same(2),
                        theme::ACCENT,
                    );
                }

                // 允许点击卡片空白区域直接切换工程
                let click_resp = ui.interact(
                    row_resp.response.rect,
                    ui.id().with(("sb_proj_row", &proj.id)),
                    Sense::click(),
                );
                if click_resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if click_resp.clicked() && delete_target.is_none() && arm_delete.is_none() {
                    select_target = Some(proj.id.clone());
                }

                ui.add_space(theme::space::S);
            }

            if let Some(id) = arm_delete {
                state.confirm_delete_id = Some(id);
            }
            if let Some(id) = delete_target {
                state.confirm_delete_id = None;
                actions.push(StoryboardAction::DeleteProject { storyboard_id: id });
            } else if let Some(id) = select_target {
                state.select_local(&id);
                actions.push(StoryboardAction::SelectProject { id });
            }
        });
    theme::refract_after(ui, inner.response.rect);
}

fn draw_script_composer_card(
    ui: &mut egui::Ui,
    state: &mut StoryboardStudioState,
    actions: &mut Vec<StoryboardAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("快速起草剧本")
                        .size(theme::text::SUBTITLE)
                        .color(theme::INK),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !state.draft_script.is_empty() || !state.draft_title.is_empty() {
                        if subtle_text_button(ui, "清空", theme::FAINT).clicked() {
                            state.draft_title.clear();
                            state.draft_script.clear();
                        }
                    }
                });
            });
            ui.add_space(theme::space::S);

            // 标题输入
            field_label(ui, "短片标题");
            ui.add(
                egui::TextEdit::singleline(&mut state.draft_title)
                    .desired_width(f32::INFINITY)
                    .hint_text("例如：月夜书房序章")
                    .font(FontId::proportional(theme::text::BODY)),
            );
            ui.add_space(theme::space::S);

            // 多行剧本框
            field_label(ui, "一句话灵感或完整剧本");
            ui.add(
                egui::TextEdit::multiline(&mut state.draft_script)
                    .desired_width(f32::INFINITY)
                    .desired_rows(5)
                    .hint_text("输入创意剧情或口播文稿，系统将自动拆解镜头、景别、运镜与字幕…")
                    .font(FontId::proportional(theme::text::BODY)),
            );
            ui.add_space(theme::space::S);

            // 4 种视觉风格芯片
            field_label(ui, "视觉风格");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (slug, label) in STYLE_PRESETS {
                    let selected = state.draft_style == slug;
                    if theme::pill_button(ui, label, selected, vec2(0.0, 26.0)).clicked() {
                        state.draft_style = slug.to_owned();
                    }
                }
            });
            ui.add_space(theme::space::S);

            // 5 种配乐芯片（含无配乐）
            field_label(ui, "原创配乐");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (template_id, label) in BGM_PRESETS {
                    let selected = state.draft_bgm.as_deref() == template_id;
                    if theme::pill_button(ui, label, selected, vec2(0.0, 26.0)).clicked() {
                        state.draft_bgm = template_id.map(str::to_owned);
                    }
                }
            });
            ui.add_space(theme::space::S);

            // 3 种画幅芯片
            field_label(ui, "成片画幅");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for aspect in StoryboardAspect::ALL {
                    let selected = state.draft_aspect == aspect;
                    if theme::pill_button(ui, aspect.label(), selected, vec2(0.0, 26.0)).clicked() {
                        state.draft_aspect = aspect;
                    }
                }
            });
            ui.add_space(theme::space::S);

            // 目标镜头数滑块
            ui.horizontal(|ui| {
                field_label(ui, "目标镜头数");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} 镜", state.draft_target_shots))
                            .size(theme::text::CAPTION)
                            .color(theme::ACCENT),
                    );
                });
            });
            ui.add(
                egui::Slider::new(&mut state.draft_target_shots, 2..=12)
                    .show_value(false)
                    .clamping(egui::SliderClamping::Always),
            );
            ui.add_space(theme::space::M);

            // 智能拆镜生成主按钮
            let can_create = !state.draft_script.trim().is_empty() && !state.busy;
            let btn_w = ui.available_width().max(120.0);
            let create_resp =
                theme::primary_button(ui, "智能拆镜生成", can_create, vec2(btn_w, 38.0));
            if create_resp.clicked() && can_create {
                let title = if state.draft_title.trim().is_empty() {
                    derive_fallback_title(&state.draft_script)
                } else {
                    state.draft_title.trim().to_owned()
                };
                let (width, height) = state.draft_aspect.dimensions();
                actions.push(StoryboardAction::CreateFromScript {
                    title,
                    script: state.draft_script.trim().to_owned(),
                    style_preset: state.draft_style.clone(),
                    bgm_template_id: state.draft_bgm.clone(),
                    target_shots: state.draft_target_shots,
                    width,
                    height,
                    fps: 30,
                });
            }
            if !can_create && !state.busy {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("填写一句话剧本或点选右侧示例，即可自动生成分镜流。")
                        .size(theme::text::MICRO)
                        .color(theme::FAINT),
                );
            }
        });
    theme::refract_after(ui, inner.response.rect);
}

fn derive_fallback_title(script: &str) -> String {
    let cleaned: String = script
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(14)
        .collect();
    if cleaned.is_empty() {
        "未命名光影短片".to_owned()
    } else {
        cleaned
    }
}

// ─────────────────────────────── 右侧主舞台：空态欢迎卡 ───────────────────────────────

fn draw_empty_welcome_stage(ui: &mut egui::Ui, state: &mut StoryboardStudioState) {
    let inner = theme::glass_raised()
        .inner_margin(Margin::same(22))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (star_rect, _) = ui.allocate_exact_size(vec2(22.0, 24.0), Sense::hover());
                theme::sparkle(ui.painter(), star_rect.center(), 9.0, theme::LAVENDER);
                ui.label(
                    RichText::new("从一句话灵感，直达电影级分镜与原创配乐")
                        .size(theme::text::TITLE)
                        .color(theme::INK),
                );
            });
            ui.add_space(theme::space::S);
            ui.label(
                RichText::new(
                    "选择已有分镜工程继续精修，或在左侧输入剧本自动拆镜；也可以先试试下面三个导演示例剧本，一键填入即可体验全流程。",
                )
                .size(theme::text::BODY)
                .color(theme::DIM),
            );
            ui.add_space(theme::space::M);

            // 三步流水线指引胶囊
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                paint_badge(ui, "1. 起草剧本自动拆镜", theme::ACCENT);
                ui.label(RichText::new("→").size(theme::text::CAPTION).color(theme::FAINT));
                paint_badge(ui, "2. 绑定图库画面与运镜", theme::LAVENDER);
                ui.label(RichText::new("→").size(theme::text::CAPTION).color(theme::FAINT));
                paint_badge(ui, "3. 一键装配视频与配乐", theme::OK);
            });

            ui.add_space(theme::space::L);
            ui.label(
                RichText::new("一键填入示例剧本")
                    .size(theme::text::SUBTITLE)
                    .color(theme::INK),
            );
            ui.add_space(theme::space::S);

            let avail_w = ui.available_width();
            let cols = if avail_w >= 660.0 { 3 } else { 1 };
            let card_gap = theme::space::M;
            let card_w = if cols == 3 {
                ((avail_w - card_gap * 2.0) / 3.0).max(180.0)
            } else {
                avail_w
            };

            let mut chosen_preset: Option<usize> = None;
            if cols == 3 {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = card_gap;
                    for (idx, preset) in SAMPLE_SCRIPT_PRESETS.iter().enumerate() {
                        ui.allocate_ui_with_layout(
                            vec2(card_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                if draw_sample_preset_card(ui, idx, preset) {
                                    chosen_preset = Some(idx);
                                }
                            },
                        );
                    }
                });
            } else {
                for (idx, preset) in SAMPLE_SCRIPT_PRESETS.iter().enumerate() {
                    if draw_sample_preset_card(ui, idx, preset) {
                        chosen_preset = Some(idx);
                    }
                    ui.add_space(theme::space::S);
                }
            }

            if let Some(idx) = chosen_preset {
                state.apply_sample_preset(idx);
            }
        });
    theme::refract_after(ui, inner.response.rect);
}

fn draw_sample_preset_card(
    ui: &mut egui::Ui,
    idx: usize,
    preset: &StoryboardSamplePreset,
) -> bool {
    let accent = match idx {
        0 => theme::WARN,
        1 => theme::ACCENT,
        _ => theme::OK,
    };
    let mut clicked = false;
    let card = egui::Frame::new()
        .fill(theme::GLASS_LO)
        .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
        .stroke(Stroke::new(1.0_f32, theme::EDGE))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                paint_mini_tag(ui, &format!("{} 镜", preset.target_shots), accent);
                ui.label(
                    RichText::new(preset.name)
                        .size(theme::text::SUBTITLE)
                        .color(theme::INK),
                );
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(preset.subtitle)
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
            ui.add_space(theme::space::S);
            ui.label(
                RichText::new(preset.script)
                    .size(theme::text::CAPTION)
                    .color(theme::DIM),
            );
            ui.add_space(theme::space::M);
            let btn_w = ui.available_width().max(100.0);
            if glass_action_button(
                ui,
                &format!("填入「{}」", preset.name),
                true,
                true,
                vec2(btn_w, 32.0),
            )
            .clicked()
            {
                clicked = true;
            }
        });
    theme::paint_top_light(ui.painter(), card.response.rect, theme::RADIUS_CARD, 0.7);
    clicked
}

// ─────────────────────────────── 右侧主舞台：分镜工程与卡片流 ───────────────────────────────

fn draw_active_storyboard_stage(
    ui: &mut egui::Ui,
    state: &mut StoryboardStudioState,
    gallery: &[StoryboardGalleryChoice<'_>],
    actions: &mut Vec<StoryboardAction>,
) {
    let mut project = match state.editing.clone() {
        Some(p) => p,
        None => return,
    };
    let mut mutated = false;

    // 顶部概览卡：工程标题、统计胶囊、关联视频/配乐快捷跳转胶囊
    let header_inner = theme::glass_raised()
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("当前分镜工程")
                                .size(theme::text::MICRO)
                                .color(theme::FAINT),
                        );
                        ui.add_space(theme::space::XS);
                        paint_mini_tag(
                            ui,
                            &format!("共 {} 镜", project.shots.len()),
                            theme::ACCENT,
                        );
                        paint_mini_tag(
                            ui,
                            &format!("总时长 {}", format_duration_cn(project.total_duration_ms)),
                            theme::LAVENDER,
                        );
                        paint_mini_tag(
                            ui,
                            &format!("{}×{} · {} 帧/秒", project.width, project.height, project.fps),
                            theme::DIM,
                        );
                    });
                    ui.add_space(6.0);
                    let title_edit = ui.add(
                        egui::TextEdit::singleline(&mut project.title)
                            .desired_width((ui.available_width() * 0.56).clamp(180.0, 420.0))
                            .font(FontId::proportional(theme::text::TITLE)),
                    );
                    if title_edit.changed() {
                        mutated = true;
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = theme::space::S;

                    // 关联 MIDI 配乐快捷胶囊
                    if let Some(midi_id) = project.linked_midi_project_id.clone() {
                        if linked_jump_capsule(ui, "打开配乐工程 →", theme::LAVENDER).clicked() {
                            actions.push(StoryboardAction::OpenLinkedMidi {
                                midi_project_id: midi_id,
                            });
                        }
                    }

                    // 关联视频工程快捷胶囊
                    if let Some(video_id) = project.linked_video_project_id.clone() {
                        if linked_jump_capsule(ui, "打开视频工程 →", theme::OK).clicked() {
                            actions.push(StoryboardAction::OpenLinkedVideo {
                                video_project_id: video_id,
                            });
                        }
                    }
                });
            });

            ui.add_space(theme::space::S);
            // 工程级风格与配乐微调行
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                ui.label(
                    RichText::new("风格：")
                        .size(theme::text::CAPTION)
                        .color(theme::FAINT),
                );
                for (slug, label) in STYLE_PRESETS {
                    let selected = project.style_preset == slug;
                    if theme::pill_button(ui, label, selected, vec2(0.0, 24.0)).clicked()
                        && !selected
                    {
                        project.style_preset = slug.to_owned();
                        mutated = true;
                    }
                }

                ui.add_space(theme::space::S);
                ui.label(
                    RichText::new("配乐：")
                        .size(theme::text::CAPTION)
                        .color(theme::FAINT),
                );
                for (bgm_id, label) in BGM_PRESETS {
                    let selected = project.bgm_template_id.as_deref() == bgm_id;
                    if theme::pill_button(ui, label, selected, vec2(0.0, 24.0)).clicked()
                        && !selected
                    {
                        project.bgm_template_id = bgm_id.map(str::to_owned);
                        mutated = true;
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready_count = project
                        .shots
                        .iter()
                        .filter(|s| s.gallery_asset_id.is_some() || s.status == "assembled")
                        .count();
                    ui.label(
                        RichText::new(format!(
                            "已配图 {}/{} 镜",
                            ready_count,
                            project.shots.len()
                        ))
                        .size(theme::text::CAPTION)
                        .color(if ready_count == project.shots.len() && !project.shots.is_empty() {
                            theme::OK
                        } else {
                            theme::DIM
                        }),
                    );
                });
            });
        });
    theme::refract_after(ui, header_inner.response.rect);

    ui.add_space(theme::space::M);

    // 导演分镜卡片流
    let mut move_up_idx: Option<usize> = None;
    let mut move_down_idx: Option<usize> = None;
    let mut insert_after_idx: Option<usize> = None;
    let mut delete_idx: Option<usize> = None;

    let shot_count = project.shots.len();
    let storyboard_id = project.id.clone();

    for idx in 0..shot_count {
        let shot = &mut project.shots[idx];
        let is_binding = state.binding_shot_id.as_deref() == Some(shot.id.as_str());
        let mut toggle_binding = false;
        let mut picked_asset: Option<(String, String)> = None;
        let mut clear_asset = false;

        let card_inner = theme::glass_card()
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                // ── 卡片顶栏：镜号徽章 + 标题编辑 + 状态徽章 + 上移/下移/插入/删除 ──
                ui.horizontal(|ui| {
                    paint_shot_number_badge(ui, idx + 1, shot.kind.accent_color());

                    let title_resp = ui.add(
                        egui::TextEdit::singleline(&mut shot.title)
                            .desired_width((ui.available_width() * 0.42).clamp(130.0, 300.0))
                            .hint_text("镜头标题")
                            .font(FontId::proportional(theme::text::SUBTITLE)),
                    );
                    if title_resp.changed() {
                        mutated = true;
                    }

                    let (status_label, status_color) = shot_status_badge(&shot.status);
                    paint_badge(ui, status_label, status_color);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        if compact_icon_action(ui, "删除", shot_count > 1, theme::ERR).clicked() {
                            delete_idx = Some(idx);
                        }
                        if compact_icon_action(ui, "增一镜", shot_count < 64, theme::OK).clicked() {
                            insert_after_idx = Some(idx);
                        }
                        if compact_icon_action(
                            ui,
                            "下移",
                            idx + 1 < shot_count,
                            theme::DIM,
                        )
                        .clicked()
                        {
                            move_down_idx = Some(idx);
                        }
                        if compact_icon_action(ui, "上移", idx > 0, theme::DIM).clicked() {
                            move_up_idx = Some(idx);
                        }
                    });
                });

                ui.add_space(theme::space::S);

                // ── 镜型切换芯片行 ──
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                    ui.label(
                        RichText::new("镜头类型")
                            .size(theme::text::CAPTION)
                            .color(theme::FAINT),
                    );
                    for kind in StoryboardShotKind::ALL {
                        let selected = shot.kind == kind;
                        if theme::pill_button(ui, kind.label(), selected, vec2(0.0, 24.0)).clicked()
                            && !selected
                        {
                            shot.kind = kind;
                            mutated = true;
                        }
                    }
                });

                ui.add_space(theme::space::S);

                // ── 卡片主体：左缩略图绑定区 + 右文案与运镜参数区 ──
                let body_w = ui.available_width();
                let preview_col_w = 174.0_f32.min((body_w * 0.34).max(148.0));
                let editor_col_w = (body_w - preview_col_w - theme::space::M).max(200.0);

                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::space::M;

                    // 左列：图库缩略图预览与选图绑定按钮
                    ui.allocate_ui_with_layout(
                        vec2(preview_col_w, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            let bound_choice = find_bound_gallery_choice(shot, gallery);
                            draw_shot_thumbnail_frame(
                                ui,
                                preview_col_w,
                                shot,
                                bound_choice,
                                &mut toggle_binding,
                            );
                            ui.add_space(6.0);

                            let bind_btn_label = if is_binding {
                                "收起图库"
                            } else if shot.gallery_asset_id.is_some() {
                                "更换画面"
                            } else {
                                "选图绑定"
                            };
                            if glass_action_button(
                                ui,
                                bind_btn_label,
                                true,
                                is_binding || shot.gallery_asset_id.is_none(),
                                vec2(preview_col_w, 30.0),
                            )
                            .clicked()
                            {
                                toggle_binding = true;
                            }

                            if shot.gallery_asset_id.is_some() {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if subtle_text_button(ui, "清除绑定", theme::FAINT).clicked() {
                                        clear_asset = true;
                                    }
                                });
                            }
                        },
                    );

                    // 右列：画面提示词、口播旁白、时长滑块、运镜与转场芯片
                    ui.allocate_ui_with_layout(
                        vec2(editor_col_w, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            field_label(ui, "画面提示词");
                            let prompt_edit = ui.add(
                                egui::TextEdit::multiline(&mut shot.visual_prompt)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(2)
                                    .hint_text("描述构图、景别、光影色调与主体细节…")
                                    .font(FontId::proportional(theme::text::CAPTION)),
                            );
                            if prompt_edit.changed() {
                                mutated = true;
                            }

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                field_label(ui, "口播旁白与字幕");
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} 字",
                                                shot.narration.chars().count()
                                            ))
                                            .size(theme::text::MICRO)
                                            .color(theme::FAINT),
                                        );
                                    },
                                );
                            });
                            let narration_edit = ui.add(
                                egui::TextEdit::multiline(&mut shot.narration)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(2)
                                    .hint_text("输入该镜旁白或花字字幕内容…")
                                    .font(FontId::proportional(theme::text::CAPTION)),
                            );
                            if narration_edit.changed() {
                                mutated = true;
                            }

                            ui.add_space(8.0);

                            // 时长滑块（0.5 秒 ~ 15.0 秒）
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("镜头时长")
                                        .size(theme::text::CAPTION)
                                        .color(theme::FAINT),
                                );
                                let mut secs =
                                    (shot.duration_ms as f32 / 1000.0).clamp(0.5, 15.0);
                                let slider = ui.add(
                                    egui::Slider::new(&mut secs, 0.5..=15.0)
                                        .step_by(0.1)
                                        .show_value(false)
                                        .clamping(egui::SliderClamping::Always),
                                );
                                if slider.changed() {
                                    shot.duration_ms = ((secs * 10.0).round() as u64) * 100;
                                    mutated = true;
                                }
                                ui.label(
                                    RichText::new(format_duration_cn(shot.duration_ms))
                                        .size(theme::text::CAPTION)
                                        .color(theme::ACCENT),
                                );
                            });

                            ui.add_space(6.0);

                            // 运镜芯片
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                                ui.label(
                                    RichText::new("运镜")
                                        .size(theme::text::CAPTION)
                                        .color(theme::FAINT),
                                );
                                for (slug, label) in KEN_BURNS_OPTIONS {
                                    let selected = shot.ken_burns == slug;
                                    if theme::pill_button(ui, label, selected, vec2(0.0, 23.0))
                                        .clicked()
                                        && !selected
                                    {
                                        shot.ken_burns = slug.to_owned();
                                        mutated = true;
                                    }
                                }
                            });

                            ui.add_space(5.0);

                            // 转场芯片
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                                ui.label(
                                    RichText::new("转场")
                                        .size(theme::text::CAPTION)
                                        .color(theme::FAINT),
                                );
                                for (slug, label) in TRANSITION_OPTIONS {
                                    let selected = shot.transition == slug;
                                    if theme::pill_button(ui, label, selected, vec2(0.0, 23.0))
                                        .clicked()
                                        && !selected
                                    {
                                        shot.transition = slug.to_owned();
                                        mutated = true;
                                    }
                                }
                            });
                        },
                    );
                });

                // ── 展开式图库缩略图选择网格 ──
                if is_binding {
                    ui.add_space(theme::space::M);
                    draw_inline_gallery_picker(
                        ui,
                        idx + 1,
                        shot,
                        gallery,
                        &mut picked_asset,
                        &mut toggle_binding,
                    );
                }
            });
        theme::refract_after(ui, card_inner.response.rect);

        if toggle_binding {
            if is_binding {
                state.binding_shot_id = None;
            } else {
                state.binding_shot_id = Some(shot.id.clone());
            }
        }
        if clear_asset {
            shot.gallery_job_id = None;
            shot.gallery_asset_id = None;
            if shot.status == "asset_ready" {
                shot.status = "planned".to_owned();
            }
            mutated = true;
        }
        if let Some((job_id, asset_id)) = picked_asset {
            shot.gallery_job_id = Some(job_id.clone());
            shot.gallery_asset_id = Some(asset_id.clone());
            shot.status = "asset_ready".to_owned();
            state.binding_shot_id = None;
            actions.push(StoryboardAction::BindShotAsset {
                storyboard_id: storyboard_id.clone(),
                shot_id: shot.id.clone(),
                job_id,
                asset_id,
            });
        }

        ui.add_space(theme::space::M);
    }

    // 应用镜头的顺序调整与增删操作
    if let Some(i) = move_up_idx {
        if i > 0 && i < project.shots.len() {
            project.shots.swap(i - 1, i);
            mutated = true;
        }
    } else if let Some(i) = move_down_idx {
        if i + 1 < project.shots.len() {
            project.shots.swap(i, i + 1);
            mutated = true;
        }
    } else if let Some(i) = insert_after_idx {
        let insert_pos = (i + 1).min(project.shots.len());
        let new_shot = state.allocate_local_shot(insert_pos);
        project.shots.insert(insert_pos, new_shot);
        mutated = true;
    } else if let Some(i) = delete_idx {
        if project.shots.len() > 1 && i < project.shots.len() {
            let removed = project.shots.remove(i);
            if state.binding_shot_id.as_deref() == Some(removed.id.as_str()) {
                state.binding_shot_id = None;
            }
            mutated = true;
        }
    }

    // 底部追加镜头按钮
    let add_w = ui.available_width().max(180.0);
    if glass_action_button(
        ui,
        "＋ 在末尾追加新分镜",
        project.shots.len() < 64,
        false,
        vec2(add_w, 36.0),
    )
    .clicked()
    {
        let next_idx = project.shots.len();
        let new_shot = state.allocate_local_shot(next_idx);
        project.shots.push(new_shot);
        mutated = true;
    }

    if mutated {
        recompute_project_metrics(&mut project);
        state.dirty = true;
    }
    state.editing = Some(project);
}

fn find_bound_gallery_choice<'a>(
    shot: &StoryboardShot,
    gallery: &'a [StoryboardGalleryChoice<'a>],
) -> Option<&'a StoryboardGalleryChoice<'a>> {
    let asset_id = shot.gallery_asset_id.as_deref()?;
    if let Some(job_id) = shot.gallery_job_id.as_deref() {
        if let Some(exact) = gallery
            .iter()
            .find(|g| g.job_id == job_id && g.asset_id == asset_id)
        {
            return Some(exact);
        }
    }
    gallery.iter().find(|g| g.asset_id == asset_id)
}

fn draw_shot_thumbnail_frame(
    ui: &mut egui::Ui,
    width: f32,
    shot: &StoryboardShot,
    bound: Option<&StoryboardGalleryChoice<'_>>,
    toggle_binding: &mut bool,
) {
    let height = (width * 0.62).clamp(92.0, 118.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let painter = ui.painter();
    let radius = theme::RADIUS_SMALL;

    painter.rect_filled(rect, CornerRadius::same(radius), theme::GLASS_LO);

    if let Some(choice) = bound {
        if let Some(tex) = choice.texture {
            let uv = cover_uv(tex.size_vec2(), rect.size());
            theme::paint_rounded_image(painter, tex.id(), rect, uv, radius, theme::GLASS_LO);
            // 底部柔和渐暗文字角标
            let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 22.0), rect.max);
            painter.rect_filled(
                bar,
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: radius,
                    se: radius,
                },
                Color32::from_rgba_unmultiplied(12, 12, 32, 185),
            );
            let clipped = painter.with_clip_rect(bar.shrink2(vec2(6.0, 0.0)));
            clipped.text(
                pos2(bar.left() + 6.0, bar.center().y),
                Align2::LEFT_CENTER,
                truncate_label(choice.label, 14),
                FontId::proportional(theme::text::MICRO),
                theme::INK,
            );
        } else {
            paint_placeholder_frame(painter, rect, "已绑定画面 · 加载预览中", theme::ACCENT);
        }
    } else if shot.gallery_asset_id.is_some() {
        paint_placeholder_frame(painter, rect, "已绑定图库素材", theme::ACCENT);
    } else {
        paint_placeholder_frame(painter, rect, "点击选图绑定画面", theme::FAINT);
    }

    let border_col = if resp.hovered() {
        Color32::from_rgba_unmultiplied(210, 206, 255, 190)
    } else if shot.gallery_asset_id.is_some() {
        Color32::from_rgba_unmultiplied(142, 166, 255, 140)
    } else {
        theme::EDGE
    };
    painter.rect_stroke(
        rect,
        CornerRadius::same(radius),
        Stroke::new(1.0_f32, border_col),
        StrokeKind::Inside,
    );

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if resp.clicked() {
        *toggle_binding = true;
    }
}

fn paint_placeholder_frame(painter: &egui::Painter, rect: Rect, text: &str, tone: Color32) {
    // 电影取景框四角 L 形标线
    let inset = 12.0;
    let arm = 10.0;
    let stroke = Stroke::new(
        1.2_f32,
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 110),
    );
    let inner = rect.shrink(inset);
    if inner.width() > arm * 2.0 && inner.height() > arm * 2.0 {
        // 左上
        painter.line_segment(
            [inner.left_top(), pos2(inner.left() + arm, inner.top())],
            stroke,
        );
        painter.line_segment(
            [inner.left_top(), pos2(inner.left(), inner.top() + arm)],
            stroke,
        );
        // 右上
        painter.line_segment(
            [inner.right_top(), pos2(inner.right() - arm, inner.top())],
            stroke,
        );
        painter.line_segment(
            [inner.right_top(), pos2(inner.right(), inner.top() + arm)],
            stroke,
        );
        // 左下
        painter.line_segment(
            [
                inner.left_bottom(),
                pos2(inner.left() + arm, inner.bottom()),
            ],
            stroke,
        );
        painter.line_segment(
            [
                inner.left_bottom(),
                pos2(inner.left(), inner.bottom() - arm),
            ],
            stroke,
        );
        // 右下
        painter.line_segment(
            [
                inner.right_bottom(),
                pos2(inner.right() - arm, inner.bottom()),
            ],
            stroke,
        );
        painter.line_segment(
            [
                inner.right_bottom(),
                pos2(inner.right(), inner.bottom() - arm),
            ],
            stroke,
        );
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(theme::text::MICRO),
        tone,
    );
}

fn draw_inline_gallery_picker(
    ui: &mut egui::Ui,
    shot_number: usize,
    shot: &StoryboardShot,
    gallery: &[StoryboardGalleryChoice<'_>],
    picked_asset: &mut Option<(String, String)>,
    toggle_binding: &mut bool,
) {
    theme::glass_sunken().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "为第 {shot_number:02} 镜选择图库画面（共 {} 项可用）",
                    gallery.len()
                ))
                .size(theme::text::CAPTION)
                .color(theme::INK),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if subtle_text_button(ui, "关闭", theme::FAINT).clicked() {
                    *toggle_binding = true;
                }
            });
        });
        ui.add_space(theme::space::S);

        if gallery.is_empty() {
            ui.label(
                RichText::new("图库中暂无可绑定画面，请先前往云端生图或导入素材。")
                    .size(theme::text::CAPTION)
                    .color(theme::FAINT),
            );
            return;
        }

        let avail_w = ui.available_width();
        let tile_gap = 8.0;
        let min_tile_w = 112.0;
        let cols = ((avail_w + tile_gap) / (min_tile_w + tile_gap))
            .floor()
            .max(2.0) as usize;
        let tile_w = ((avail_w - tile_gap * (cols.saturating_sub(1) as f32)) / cols as f32)
            .max(96.0);
        let tile_h = (tile_w * 0.68).clamp(68.0, 96.0);

        for row in gallery.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tile_gap;
                for choice in row {
                    let is_current = shot.gallery_asset_id.as_deref() == Some(choice.asset_id)
                        && shot
                            .gallery_job_id
                            .as_deref()
                            .is_none_or(|j| j == choice.job_id);
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(tile_w, tile_h + 22.0), Sense::click());
                    let img_rect = Rect::from_min_size(rect.min, vec2(tile_w, tile_h));
                    let painter = ui.painter();

                    painter.rect_filled(
                        rect,
                        CornerRadius::same(10),
                        if is_current {
                            Color32::from_rgba_unmultiplied(128, 146, 255, 62)
                        } else if resp.hovered() {
                            theme::GLASS_HI
                        } else {
                            theme::GLASS
                        },
                    );

                    if let Some(tex) = choice.texture {
                        let uv = cover_uv(tex.size_vec2(), img_rect.size());
                        theme::paint_rounded_image(
                            painter,
                            tex.id(),
                            img_rect.shrink(2.0),
                            uv,
                            8,
                            theme::GLASS_LO,
                        );
                    } else {
                        painter.rect_filled(
                            img_rect.shrink(2.0),
                            CornerRadius::same(8),
                            theme::GLASS_LO,
                        );
                        painter.text(
                            img_rect.center(),
                            Align2::CENTER_CENTER,
                            "缩略图加载中",
                            FontId::proportional(theme::text::MICRO),
                            theme::FAINT,
                        );
                    }

                    if is_current {
                        let tag_rect =
                            Rect::from_min_size(img_rect.left_top() + vec2(6.0, 6.0), vec2(48.0, 17.0));
                        painter.rect_filled(
                            tag_rect,
                            CornerRadius::same(6),
                            Color32::from_rgba_unmultiplied(36, 48, 118, 220),
                        );
                        painter.text(
                            tag_rect.center(),
                            Align2::CENTER_CENTER,
                            "已绑定",
                            FontId::proportional(10.0),
                            theme::OK,
                        );
                    }

                    let label_rect =
                        Rect::from_min_max(pos2(rect.left() + 6.0, img_rect.bottom()), rect.max);
                    painter.with_clip_rect(label_rect).text(
                        pos2(label_rect.left(), label_rect.center().y),
                        Align2::LEFT_CENTER,
                        truncate_label(choice.label, 12),
                        FontId::proportional(theme::text::MICRO),
                        if is_current { theme::INK } else { theme::DIM },
                    );

                    painter.rect_stroke(
                        rect,
                        CornerRadius::same(10),
                        Stroke::new(
                            if is_current { 1.5_f32 } else { 1.0_f32 },
                            if is_current {
                                theme::ACCENT
                            } else if resp.hovered() {
                                Color32::from_rgba_unmultiplied(230, 226, 255, 160)
                            } else {
                                theme::EDGE
                            },
                        ),
                        StrokeKind::Inside,
                    );

                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        *picked_asset =
                            Some((choice.job_id.to_owned(), choice.asset_id.to_owned()));
                    }
                }
            });
            ui.add_space(tile_gap);
        }
    });
}

// ─────────────────────────────── 通用视觉小原语 ───────────────────────────────

fn cover_uv(image_size: Vec2, target_size: Vec2) -> Rect {
    let img_aspect = image_size.x / image_size.y.max(1.0);
    let dst_aspect = target_size.x / target_size.y.max(1.0);
    if img_aspect > dst_aspect {
        let crop = (dst_aspect / img_aspect).clamp(0.0, 1.0);
        Rect::from_min_max(pos2((1.0 - crop) * 0.5, 0.0), pos2((1.0 + crop) * 0.5, 1.0))
    } else {
        let crop = (img_aspect / dst_aspect).clamp(0.0, 1.0);
        Rect::from_min_max(pos2(0.0, (1.0 - crop) * 0.5), pos2(1.0, (1.0 + crop) * 0.5))
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

fn field_label(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label)
            .size(theme::text::CAPTION)
            .color(theme::FAINT),
    );
}

fn paint_shot_number_badge(ui: &mut egui::Ui, number: usize, tone: Color32) {
    let text = format!("第 {number:02} 镜");
    let galley = ui.painter().layout_no_wrap(
        text,
        FontId::proportional(theme::text::CAPTION),
        theme::INK,
    );
    let size = vec2(galley.size().x + 16.0, 24.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 46),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 160),
        ),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        theme::INK,
    );
}

fn paint_badge(ui: &mut egui::Ui, label: &str, tone: Color32) {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        tone,
    );
    let size = vec2(galley.size().x + 14.0, 21.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(9),
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 30),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 120),
        ),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        tone,
    );
}

fn paint_mini_tag(ui: &mut egui::Ui, label: &str, tone: Color32) {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        tone,
    );
    let size = vec2(galley.size().x + 10.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 26),
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        tone,
    );
}

fn linked_jump_capsule(ui: &mut egui::Ui, label: &str, tone: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::CAPTION),
        theme::INK,
    );
    let size = vec2(galley.size().x + 20.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hov = theme::hover_progress(ui.ctx(), ("sb_jump_pill", resp.id), resp.hovered())
        .clamp(0.0, 1.0);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(14),
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), (42.0 + 34.0 * hov) as u8),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(14),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), (150.0 + 65.0 * hov) as u8),
        ),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        theme::INK,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn glass_action_button(
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    highlighted: bool,
    min_size: Vec2,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::CAPTION),
        if !enabled {
            theme::FAINT
        } else if highlighted {
            theme::INK
        } else {
            theme::DIM
        },
    );
    let size = vec2(
        min_size.x.max(galley.size().x + 20.0),
        min_size.y.max(galley.size().y + 10.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let hov = if enabled {
        theme::hover_progress(ui.ctx(), ("sb_glass_btn", resp.id), resp.hovered()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill = if !enabled {
        Color32::from_rgba_unmultiplied(32, 30, 64, 110)
    } else if highlighted {
        Color32::from_rgba_unmultiplied(128, 134, 240, (78.0 + 36.0 * hov) as u8)
    } else {
        Color32::from_rgba_unmultiplied(54, 52, 88, (76.0 + 44.0 * hov) as u8)
    };
    let stroke = if highlighted && enabled {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(230, 226, 255, 170))
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_SMALL), fill);
    if enabled && highlighted {
        theme::paint_top_light(ui.painter(), rect, theme::RADIUS_SMALL, 0.75 + 0.25 * hov);
    }
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(theme::RADIUS_SMALL),
        stroke,
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        if enabled { theme::INK } else { theme::FAINT },
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn compact_icon_action(
    ui: &mut egui::Ui,
    label: &str,
    enabled: bool,
    tone: Color32,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let color = if enabled { tone } else { Color32::from_rgba_unmultiplied(130, 128, 165, 100) };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        color,
    );
    let size = vec2(galley.size().x + 12.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let fill = if enabled && resp.hovered() {
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 38)
    } else {
        theme::GLASS_LO
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(7), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, theme::EDGE),
        StrokeKind::Inside,
    );
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn subtle_text_button(ui: &mut egui::Ui, label: &str, tone: Color32) -> egui::Response {
    let resp = ui.add(
        egui::Label::new(
            RichText::new(label)
                .size(theme::text::MICRO)
                .color(tone),
        )
        .sense(Sense::click()),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_project(id: &str, title: &str, duration_ms: u64) -> StoryboardProject {
        StoryboardProject {
            id: id.to_owned(),
            title: title.to_owned(),
            script: "夜色落在屋檐，微风吹动星光。".to_owned(),
            style_preset: "moonlight_cinema".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            bgm_template_id: Some("moonlight_nocturne".to_owned()),
            shots: vec![StoryboardShot {
                id: format!("{id}-shot-1"),
                index: 0,
                title: "片头 · 月夜开场".to_owned(),
                kind: StoryboardShotKind::HtmlTitle,
                visual_prompt: "月光电影开场建立镜头".to_owned(),
                narration: "夜色落在屋檐。".to_owned(),
                duration_ms,
                ken_burns: "zoom-in".to_owned(),
                transition: "none".to_owned(),
                html_template_id: Some("moonlight-intro".to_owned()),
                gallery_job_id: None,
                gallery_asset_id: None,
                status: "planned".to_owned(),
            }],
            linked_video_project_id: None,
            linked_midi_project_id: None,
            total_duration_ms: duration_ms,
            created_at: "2026-12-03T06:00:00Z".to_owned(),
            updated_at: "2026-12-03T06:00:00Z".to_owned(),
        }
    }

    #[test]
    fn storyboard_models_match_core_camel_case_and_snake_case_json_contract() {
        let project = StoryboardProject {
            id: "sb-001".to_owned(),
            title: "星夜纪行".to_owned(),
            script: "第一幕。第二幕。".to_owned(),
            style_preset: "moonlight_cinema".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            bgm_template_id: Some("moonlight_nocturne".to_owned()),
            shots: vec![
                StoryboardShot {
                    id: "shot-1".to_owned(),
                    index: 0,
                    title: "片头".to_owned(),
                    kind: StoryboardShotKind::HtmlTitle,
                    visual_prompt: "开场主视觉".to_owned(),
                    narration: "星河落幕之前".to_owned(),
                    duration_ms: 3200,
                    ken_burns: "zoom-in".to_owned(),
                    transition: "none".to_owned(),
                    html_template_id: Some("moonlight-intro".to_owned()),
                    gallery_job_id: None,
                    gallery_asset_id: None,
                    status: "planned".to_owned(),
                },
                StoryboardShot {
                    id: "shot-2".to_owned(),
                    index: 1,
                    title: "中景".to_owned(),
                    kind: StoryboardShotKind::ImageKenBurns,
                    visual_prompt: "静谧湖面".to_owned(),
                    narration: "微风吹过水面".to_owned(),
                    duration_ms: 4000,
                    ken_burns: "pan-right".to_owned(),
                    transition: "dissolve".to_owned(),
                    html_template_id: None,
                    gallery_job_id: Some("job-1".to_owned()),
                    gallery_asset_id: Some("asset-1".to_owned()),
                    status: "asset_ready".to_owned(),
                },
                StoryboardShot {
                    id: "shot-3".to_owned(),
                    index: 2,
                    title: "尾声".to_owned(),
                    kind: StoryboardShotKind::HtmlOutro,
                    visual_prompt: "缓拉远景".to_owned(),
                    narration: "感谢观看".to_owned(),
                    duration_ms: 3000,
                    ken_burns: "zoom-out".to_owned(),
                    transition: "fade".to_owned(),
                    html_template_id: Some("moonlight-credits".to_owned()),
                    gallery_job_id: None,
                    gallery_asset_id: None,
                    status: "assembled".to_owned(),
                },
            ],
            linked_video_project_id: Some("vp-001".to_owned()),
            linked_midi_project_id: Some("mp-001".to_owned()),
            total_duration_ms: 10200,
            created_at: "2026-12-03T06:00:00Z".to_owned(),
            updated_at: "2026-12-03T06:01:00Z".to_owned(),
        };

        let encoded = serde_json::to_value(&project).expect("serialize StoryboardProject");
        assert!(encoded.get("stylePreset").is_some());
        assert!(encoded.get("bgmTemplateId").is_some());
        assert!(encoded.get("linkedVideoProjectId").is_some());
        assert!(encoded.get("linkedMidiProjectId").is_some());
        assert!(encoded.get("totalDurationMs").is_some());
        assert!(encoded.get("createdAt").is_some());
        assert!(encoded.get("updatedAt").is_some());
        assert!(encoded.get("style_preset").is_none());

        let shots = encoded["shots"].as_array().expect("shots array");
        assert_eq!(shots[0]["kind"], "html_title");
        assert_eq!(shots[1]["kind"], "image_ken_burns");
        assert_eq!(shots[2]["kind"], "html_outro");
        assert!(shots[1].get("visualPrompt").is_some());
        assert!(shots[1].get("durationMs").is_some());
        assert!(shots[1].get("kenBurns").is_some());
        assert!(shots[1].get("galleryJobId").is_some());
        assert!(shots[1].get("galleryAssetId").is_some());
        assert!(shots[1].get("visual_prompt").is_none());

        let decoded: StoryboardProject =
            serde_json::from_value(encoded).expect("round-trip StoryboardProject");
        assert_eq!(decoded, project);
    }

    #[test]
    fn state_sync_and_apply_saved_preserve_dirty_edits_and_clean_deleted_selection() {
        let mut state = StoryboardStudioState::default();
        assert_eq!(state.draft_style, "moonlight_cinema");
        assert_eq!(state.draft_bgm.as_deref(), Some("moonlight_nocturne"));
        assert_eq!(state.draft_target_shots, 5);

        let p1 = sample_project("p1", "第一版分镜", 3000);
        state.apply_saved(p1.clone());
        assert_eq!(state.selected_id.as_deref(), Some("p1"));
        assert!(!state.dirty);
        assert_eq!(state.projects.len(), 1);

        // 模拟本地未保存编辑：sync_projects 不应粗暴覆盖用户的本地修改
        state.dirty = true;
        state.editing.as_mut().expect("editing").title = "本地草稿修改中".to_owned();
        let p1_server = sample_project("p1", "服务端旧标题", 3500);
        let p2_server = sample_project("p2", "第二个工程", 4000);
        state.sync_projects(vec![p1_server, p2_server.clone()]);
        assert_eq!(state.projects.len(), 2);
        assert_eq!(
            state.editing.as_ref().expect("editing").title,
            "本地草稿修改中"
        );

        // apply_saved 后清除 dirty 并更新列表与当前编辑副本
        let p1_saved = sample_project("p1", "已保存标题", 4200);
        state.apply_saved(p1_saved);
        assert!(!state.dirty);
        assert_eq!(state.editing.as_ref().expect("editing").title, "已保存标题");
        assert_eq!(state.projects[0].title, "已保存标题");

        // 若当前选中工程在列表中消失，自动清空选中状态
        state.sync_projects(vec![p2_server]);
        assert!(state.selected_id.is_none());
        assert!(state.editing.is_none());
        assert!(!state.dirty);
    }

    #[test]
    fn sample_presets_populate_draft_fields_cleanly() {
        let mut state = StoryboardStudioState::default();
        assert_eq!(SAMPLE_SCRIPT_PRESETS.len(), 3);

        for idx in 0..SAMPLE_SCRIPT_PRESETS.len() {
            assert!(state.apply_sample_preset(idx));
            assert!(!state.draft_title.trim().is_empty());
            assert!(!state.draft_script.trim().is_empty());
            assert!(state.draft_target_shots >= 3);
            assert!(state.status_banner.contains(SAMPLE_SCRIPT_PRESETS[idx].name));
        }

        // 越界索引返回 false 且不 panic
        assert!(!state.apply_sample_preset(99));
    }

    #[test]
    fn visible_labels_are_simplified_chinese_without_raw_protocol_slugs() {
        let forbidden_raw_tokens = [
            "moonlight_cinema",
            "cyber_pulse",
            "film_orange",
            "vintage_film",
            "moonlight_nocturne",
            "zoom-in",
            "zoom-out",
            "pan-left",
            "pan-right",
            "smoothleft",
            "wipeleft",
            "asset_ready",
            "planned",
            "assembled",
            "html_title",
            "image_ken_burns",
        ];

        let mut labels: Vec<&str> = Vec::new();
        for kind in StoryboardShotKind::ALL {
            labels.push(kind.label());
        }
        for (_, l) in STYLE_PRESETS {
            labels.push(l);
        }
        for (_, l) in BGM_PRESETS {
            labels.push(l);
        }
        for (_, l) in KEN_BURNS_OPTIONS {
            labels.push(l);
        }
        for (_, l) in TRANSITION_OPTIONS {
            labels.push(l);
        }
        for aspect in StoryboardAspect::ALL {
            labels.push(aspect.label());
        }
        for status in ["planned", "asset_ready", "assembled"] {
            labels.push(shot_status_badge(status).0);
        }

        for label in labels {
            let has_cjk = label
                .chars()
                .any(|ch| ('\u{4E00}'..='\u{9FFF}').contains(&ch));
            assert!(has_cjk, "可见标签应包含简体中文: {label}");
            for raw in forbidden_raw_tokens {
                assert!(
                    !label.contains(raw),
                    "可见标签不应暴露底层协议码 {raw}: {label}"
                );
            }
        }
        assert_eq!(format_duration_cn(3500), "3.5 秒");
        assert_eq!(format_duration_cn(65_000), "1 分 05 秒");
    }

    #[test]
    fn headless_egui_renders_empty_and_active_storyboard_with_gallery_picker() {
        let ctx = egui::Context::default();
        let mut state = StoryboardStudioState::default();
        let gallery = [
            StoryboardGalleryChoice {
                job_id: "job-1",
                asset_id: "asset-1",
                label: "月夜书房主视觉",
                texture: None,
            },
            StoryboardGalleryChoice {
                job_id: "job-2",
                asset_id: "asset-2",
                label: "青瓦微光特写",
                texture: None,
            },
        ];

        // 1) 空态欢迎卡渲染
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let actions = draw_storyboard_studio(ui, &mut state, &gallery);
                assert!(actions.is_empty());
            });
        });

        // 2) 选中工程 + 展开图库绑定网格渲染
        let mut proj = sample_project("sb-render", "月夜诗意短片", 4200);
        proj.linked_video_project_id = Some("vp-1".to_owned());
        proj.linked_midi_project_id = Some("mp-1".to_owned());
        let shot_id = proj.shots[0].id.clone();
        state.apply_saved(proj);
        state.binding_shot_id = Some(shot_id);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let actions = draw_storyboard_studio(ui, &mut state, &gallery);
                assert!(actions.is_empty());
            });
        });
    }
}
