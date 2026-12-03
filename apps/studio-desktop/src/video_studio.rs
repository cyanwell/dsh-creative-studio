//! 月光液态玻璃风格「四合一月下视频工坊」独立桌面端 UI 模块。
//!
//! 集成四大子工作台：
//! 1. **多轨剪辑台（Timeline）**：素材/图库快导、玄青暗房监视器（实时叠加花字与滤镜氛围）、
//!    调色/转场/花字检视器、以及可拖拽发光播放头的多轨（V1 / T1 / A1）时间线。
//! 2. **AI 视频生成（AiVideo）**：8 种云端视频生成协议、首尾帧图库绑定、运镜词韵芯片与任务进度。
//! 3. **HTML 代码动画（HtmlMotion）**：内置 10 套动画模板、等宽代码编辑器与 Chromium+FFmpeg 渲染参数。
//! 4. **导出与工程中心（ExportHub）**：工程规格总览、本机 FFmpeg 导出开关与 MP4/WebM 合成进度。

use std::path::PathBuf;

use eframe::egui::{
    self, Color32, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
    pos2, vec2,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::theme;

// ─────────────────────────────── studio-api 镜像协议类型 ───────────────────────────────
// desktop crate 不直接依赖 studio-api，此处保持 100% 同名同 JSON Schema。

/// 云端 API 视频生成协议类型。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoProtocol {
    #[default]
    Auto,
    OpenAiVideos,
    CompatVideoGenerations,
    GoogleVeo,
    Kling,
    Runway,
    DashScopeVideo,
    SeedanceArk,
}

impl VideoProtocol {
    pub const ALL: [Self; 8] = [
        Self::Auto,
        Self::OpenAiVideos,
        Self::CompatVideoGenerations,
        Self::GoogleVeo,
        Self::Kling,
        Self::Runway,
        Self::DashScopeVideo,
        Self::SeedanceArk,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OpenAiVideos => "open-ai-videos",
            Self::CompatVideoGenerations => "compat-video-generations",
            Self::GoogleVeo => "google-veo",
            Self::Kling => "kling",
            Self::Runway => "runway",
            Self::DashScopeVideo => "dash-scope-video",
            Self::SeedanceArk => "seedance-ark",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动识别",
            Self::OpenAiVideos => "OpenAI /videos",
            Self::CompatVideoGenerations => "兼容 /video/generations",
            Self::GoogleVeo => "Google Veo",
            Self::Kling => "可灵 Kling",
            Self::Runway => "Runway",
            Self::DashScopeVideo => "百炼 DashScope",
            Self::SeedanceArk => "方舟 Seedance",
        }
    }
}

/// 内置 HTML 代码动画模板描述。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HtmlAnimationTemplate {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub html: String,
}

/// 视频滤镜调色预设风味。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoFilterPreset {
    #[default]
    None,
    Moonlight,
    Cinematic,
    Vintage,
    Cyber,
    Bw,
}

impl VideoFilterPreset {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Moonlight,
        Self::Cinematic,
        Self::Vintage,
        Self::Cyber,
        Self::Bw,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Moonlight => "moonlight",
            Self::Cinematic => "cinematic",
            Self::Vintage => "vintage",
            Self::Cyber => "cyber",
            Self::Bw => "bw",
        }
    }

    pub fn from_slug(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "moonlight" => Self::Moonlight,
            "cinematic" => Self::Cinematic,
            "vintage" => Self::Vintage,
            "cyber" => Self::Cyber,
            "bw" => Self::Bw,
            _ => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "原色",
            Self::Moonlight => "月影青紫",
            Self::Cinematic => "电影青橙",
            Self::Vintage => "复古胶片",
            Self::Cyber => "赛博霓虹",
            Self::Bw => "黑白银盐",
        }
    }
}

fn default_one() -> f32 {
    1.0
}
fn default_transition_ms() -> u64 {
    500
}
fn default_half() -> f32 {
    0.5
}
fn default_subtitle_y() -> f32 {
    0.84
}
fn default_font_size() -> u32 {
    44
}
fn default_text_color() -> String {
    "#F4F2FF".to_owned()
}
fn default_overlay_style() -> String {
    "subtitle".to_owned()
}

/// 片段级调色与视觉特效参数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoEffect {
    #[serde(default)]
    pub preset: VideoFilterPreset,
    #[serde(default)]
    pub brightness: f32,
    #[serde(default = "default_one")]
    pub contrast: f32,
    #[serde(default = "default_one")]
    pub saturation: f32,
    #[serde(default)]
    pub blur: f32,
    #[serde(default)]
    pub vignette: f32,
    #[serde(default)]
    pub sharpen: f32,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
}

impl Default for VideoEffect {
    fn default() -> Self {
        Self {
            preset: VideoFilterPreset::None,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
            vignette: 0.0,
            sharpen: 0.0,
            flip_h: false,
            flip_v: false,
        }
    }
}

impl VideoEffect {
    pub fn clamped(&self) -> Self {
        Self {
            preset: self.preset,
            brightness: self.brightness.clamp(-1.0, 1.0),
            contrast: self.contrast.clamp(0.2, 2.5),
            saturation: self.saturation.clamp(0.0, 3.0),
            blur: self.blur.clamp(0.0, 12.0),
            vignette: self.vignette.clamp(0.0, 1.0),
            sharpen: self.sharpen.clamp(0.0, 2.0),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
        }
    }
}

/// 片段间 FFmpeg `xfade` 转场类型。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VideoTransitionKind {
    #[default]
    None,
    Fade,
    Dissolve,
    WipeLeft,
    WipeRight,
    SlideUp,
    CircleOpen,
    ZoomIn,
}

impl VideoTransitionKind {
    pub const ALL: [Self; 8] = [
        Self::None,
        Self::Fade,
        Self::Dissolve,
        Self::WipeLeft,
        Self::WipeRight,
        Self::SlideUp,
        Self::CircleOpen,
        Self::ZoomIn,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Fade => "fade",
            Self::Dissolve => "dissolve",
            Self::WipeLeft => "wipe-left",
            Self::WipeRight => "wipe-right",
            Self::SlideUp => "slide-up",
            Self::CircleOpen => "circle-open",
            Self::ZoomIn => "zoom-in",
        }
    }

    pub fn from_slug(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fade" | "fadeblack" => Self::Fade,
            "dissolve" => Self::Dissolve,
            "wipe-left" | "wipeleft" => Self::WipeLeft,
            "wipe-right" | "wiperight" => Self::WipeRight,
            "slide-up" | "slideup" => Self::SlideUp,
            "circle-open" | "circleopen" => Self::CircleOpen,
            "zoom-in" | "zoomin" => Self::ZoomIn,
            _ => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "硬切",
            Self::Fade => "黑场淡化",
            Self::Dissolve => "柔光叠化",
            Self::WipeLeft => "向左擦除",
            Self::WipeRight => "向右擦除",
            Self::SlideUp => "上推切换",
            Self::CircleOpen => "光圈展开",
            Self::ZoomIn => "推镜切换",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoTransition {
    pub kind: VideoTransitionKind,
    #[serde(default = "default_transition_ms")]
    pub duration_ms: u64,
}

impl Default for VideoTransition {
    fn default() -> Self {
        Self {
            kind: VideoTransitionKind::None,
            duration_ms: 500,
        }
    }
}

/// 静态图转视频片段时的 Ken Burns 运镜预设。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum KenBurnsMotion {
    #[default]
    None,
    ZoomIn,
    ZoomOut,
    PanLeft,
    PanRight,
}

impl KenBurnsMotion {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::PanLeft,
        Self::PanRight,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ZoomIn => "zoom-in",
            Self::ZoomOut => "zoom-out",
            Self::PanLeft => "pan-left",
            Self::PanRight => "pan-right",
        }
    }

    pub fn from_slug(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zoom-in" | "zoomin" => Self::ZoomIn,
            "zoom-out" | "zoomout" => Self::ZoomOut,
            "pan-left" | "panleft" => Self::PanLeft,
            "pan-right" | "panright" => Self::PanRight,
            _ => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "静止",
            Self::ZoomIn => "推近",
            Self::ZoomOut => "拉远",
            Self::PanLeft => "左摇",
            Self::PanRight => "右摇",
        }
    }
}

/// 字幕 / 标题花字覆盖层（T1 字幕轨）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoTextOverlay {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default = "default_half")]
    pub x_ratio: f32,
    #[serde(default = "default_subtitle_y")]
    pub y_ratio: f32,
    #[serde(default = "default_font_size")]
    pub font_size: u32,
    #[serde(default = "default_text_color")]
    pub color: String,
    #[serde(default)]
    pub bg_color: Option<String>,
    #[serde(default = "default_overlay_style")]
    pub style: String,
}

/// 独立音频 / BGM 轨道片段（A1 音轨）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoAudioClip {
    pub id: String,
    pub media_id: String,
    pub name: String,
    pub source_duration_ms: u64,
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub in_ms: u64,
    pub out_ms: u64,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default)]
    pub fade_in_ms: u64,
    #[serde(default)]
    pub fade_out_ms: u64,
}

/// 工程画幅与帧率规格。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoCanvasSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for VideoCanvasSpec {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

// ─────────────────────────────── 公开视图模型与动作 ───────────────────────────────

/// 四合一视频工坊顶部子页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoSubTab {
    #[default]
    Timeline,
    AiVideo,
    HtmlMotion,
    ExportHub,
}

impl VideoSubTab {
    pub const ALL: [Self; 4] = [
        Self::Timeline,
        Self::AiVideo,
        Self::HtmlMotion,
        Self::ExportHub,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Timeline => "多轨剪辑台",
            Self::AiVideo => "AI 视频生成",
            Self::HtmlMotion => "HTML 代码动画",
            Self::ExportHub => "导出与工程",
        }
    }
}

/// 剪辑台右上角检视器页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimelineInspectorTab {
    #[default]
    Effects,
    Motion,
    Overlays,
}

impl TimelineInspectorTab {
    pub const ALL: [Self; 3] = [Self::Effects, Self::Motion, Self::Overlays];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Effects => "调色特效",
            Self::Motion => "转场变速",
            Self::Overlays => "花字字幕",
        }
    }
}

/// 单个视频工程视图模型（由宿主从 Core JSON 解析喂入）。
#[derive(Clone, Debug, PartialEq)]
pub struct VideoProjectView {
    pub id: String,
    pub name: String,
    pub updated_at: String,
    pub zoom: f32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub canvas_fps: u32,
    pub clips: Vec<VideoClipView>,
    pub overlays: Vec<OverlayView>,
    pub audio_clips: Vec<AudioClipView>,
}

/// V1 视频主轨片段视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct VideoClipView {
    pub id: String,
    pub media_id: String,
    pub name: String,
    /// `"video"` | `"image"` | `"html_anim"`
    pub kind: String,
    pub source_duration_ms: u64,
    pub in_ms: u64,
    pub out_ms: u64,
    pub speed: f32,
    pub volume: f32,
    pub preset: String,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub blur: f32,
    pub vignette: f32,
    pub sharpen: f32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub transition_kind: String,
    pub transition_ms: u64,
    pub ken_burns: String,
}

impl VideoClipView {
    /// 经过裁剪与变速后的时间线实际占位时长（毫秒）。
    pub fn effective_duration_ms(&self) -> u64 {
        let span = self.out_ms.saturating_sub(self.in_ms).max(100);
        let speed = self.speed.clamp(0.25, 4.0) as f64;
        ((span as f64) / speed).round().max(100.0) as u64
    }

    pub fn to_effect(&self) -> VideoEffect {
        VideoEffect {
            preset: VideoFilterPreset::from_slug(&self.preset),
            brightness: self.brightness,
            contrast: self.contrast,
            saturation: self.saturation,
            blur: self.blur,
            vignette: self.vignette,
            sharpen: self.sharpen,
            flip_h: self.flip_h,
            flip_v: self.flip_v,
        }
        .clamped()
    }
}

/// T1 字幕 / 花字视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayView {
    pub id: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub x_ratio: f32,
    pub y_ratio: f32,
    pub font_size: u32,
    pub color: String,
    pub style: String,
}

/// A1 音频 / BGM 轨道视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct AudioClipView {
    pub id: String,
    pub media_id: String,
    pub name: String,
    pub start_ms: u64,
    pub in_ms: u64,
    pub out_ms: u64,
    pub volume: f32,
    pub fade_in_ms: u64,
    pub fade_out_ms: u64,
}

impl AudioClipView {
    pub fn duration_ms(&self) -> u64 {
        self.out_ms.saturating_sub(self.in_ms).max(200)
    }
}

/// HTML 代码动画模板视图模型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtmlTemplateView {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub html: String,
}

impl From<HtmlAnimationTemplate> for HtmlTemplateView {
    fn from(t: HtmlAnimationTemplate) -> Self {
        Self {
            id: t.id,
            name: t.name,
            category: t.category,
            description: t.description,
            width: t.width,
            height: t.height,
            fps: t.fps,
            duration_ms: t.duration_ms,
            html: t.html,
        }
    }
}

/// 传入视频工坊的图库作品项（供时间线快速导入与 AI 视频首尾帧绑定）。
pub struct VideoGalleryItem<'a> {
    pub job_id: &'a str,
    pub asset_id: &'a str,
    pub label: &'a str,
    pub media_type: &'a str,
    pub texture: Option<&'a egui::TextureHandle>,
}

/// 导演风格包附带的推荐字幕花字样式。
#[derive(Clone, Debug, PartialEq)]
pub struct DirectorTextStyleView {
    pub style: String,
    pub color: String,
    pub bg_color: Option<String>,
    pub font_size: u32,
    pub y_ratio: f32,
}

impl Default for DirectorTextStyleView {
    fn default() -> Self {
        Self {
            style: "subtitle".to_owned(),
            color: "#F4F2FF".to_owned(),
            bg_color: None,
            font_size: 44,
            y_ratio: 0.84,
        }
    }
}

/// 一键导演风格包视图模型（对齐后端 `GET /api/v1/video/presets`）。
#[derive(Clone, Debug, PartialEq)]
pub struct DirectorPresetView {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub accent_color: String,
    pub effects: VideoEffect,
    pub transition: VideoTransition,
    pub ken_burns: KenBurnsMotion,
    pub default_speed: f32,
    pub text_style: DirectorTextStyleView,
    pub recommended_template_id: Option<String>,
}

/// 传入 AI 视频生成台的渠道选项。
#[derive(Clone, Debug)]
pub struct VideoProfileChoice<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub provider: &'a str,
    pub default_model: &'a str,
    pub models: &'a [String],
}

/// 绘制视频工坊所需的只读外部上下文。
#[derive(Default)]
pub struct VideoStudioContext<'a> {
    pub projects: &'a [VideoProjectView],
    pub selected_project_id: Option<&'a str>,
    pub gallery: &'a [VideoGalleryItem<'a>],
    pub profiles: &'a [VideoProfileChoice<'a>],
    pub html_templates: &'a [HtmlTemplateView],
    pub monitor_texture: Option<&'a egui::TextureHandle>,
    pub preview_engine: Option<&'a crate::video_preview::VideoPreviewEngine>,
    pub hw_display_name: Option<&'a str>,
    pub hw_accelerated: bool,
    pub director_presets: &'a [DirectorPresetView],
    pub ffmpeg_available: Option<bool>,
    pub export_enabled: bool,
    pub export_status: Option<&'a str>,
    pub export_progress: Option<u8>,
    pub ai_job_status: Option<&'a str>,
    pub ai_job_progress: Option<u8>,
    pub html_job_status: Option<&'a str>,
    pub html_job_progress: Option<u8>,
    pub status_banner: Option<&'a str>,
}

/// 视频工坊向宿主 `app.rs` 回传的全部外部动作。
#[derive(Clone, Debug)]
pub enum VideoStudioAction {
    RefreshProjects,
    CreateProject {
        name: String,
        width: u32,
        height: u32,
        fps: u32,
    },
    SelectProject {
        id: String,
    },
    DeleteProject {
        id: String,
    },
    UploadLocalVideo {
        project_id: String,
        file: PathBuf,
    },
    UploadLocalAudio {
        project_id: String,
        file: PathBuf,
    },
    ImportGalleryToProject {
        project_id: String,
        job_id: String,
        asset_id: String,
        duration_ms: u64,
        ken_burns: String,
    },
    ApplyEdit {
        project_id: String,
        edit_json: Value,
    },
    RequestFramePreview {
        project_id: String,
        at_ms: u64,
    },
    RequestScrubFrame {
        project_id: String,
        at_ms: u64,
    },
    ExportProject {
        project_id: String,
        format: String,
    },
    GenerateAiVideo {
        payload: Value,
    },
    LoadHtmlTemplates,
    RenderHtmlAnimation {
        payload: Value,
    },
    EnableVideoExport,
}

/// 视频工坊持久化前端状态。
#[derive(Clone, Debug)]
pub struct VideoStudioState {
    pub active_tab: VideoSubTab,
    pub inspector_tab: TimelineInspectorTab,
    pub playhead_ms: u64,
    pub playing: bool,
    pub selected_clip_id: Option<String>,
    pub selected_overlay_id: Option<String>,
    pub selected_audio_id: Option<String>,
    pub notice: String,

    // 新建工程表单
    pub new_project_name: String,
    pub new_project_aspect: usize, // 0=16:9, 1=9:16, 2=1:1
    pub new_project_fps: u32,

    // 图库图片快速入轨配置
    pub gallery_import_duration_ms: u64,
    pub gallery_import_ken_burns: KenBurnsMotion,

    // 检视器片段编辑缓冲
    synced_clip_id: Option<String>,
    pub edit_effect: VideoEffect,
    pub edit_transition_kind: VideoTransitionKind,
    pub edit_transition_ms: u64,
    pub edit_speed: f32,
    pub edit_volume: f32,
    pub edit_ken_burns: KenBurnsMotion,
    pub edit_in_ms: u64,
    pub edit_out_ms: u64,
    pub edit_still_duration_ms: u64,

    // 花字新增表单
    pub overlay_text: String,
    pub overlay_start_ms: u64,
    pub overlay_end_ms: u64,
    pub overlay_x: f32,
    pub overlay_y: f32,
    pub overlay_font_size: u32,
    pub overlay_style: String,
    pub overlay_color: String,

    // AI 视频生成台状态
    pub ai_profile_id: String,
    pub ai_model: String,
    pub ai_protocol: VideoProtocol,
    pub ai_prompt: String,
    pub ai_negative_prompt: String,
    pub ai_duration_secs: u32,
    pub ai_aspect_ratio: String,
    pub ai_fps: u32,
    pub ai_generate_audio: bool,
    pub ai_attach_to_project: bool,
    pub ai_first_frame: Option<(String, String, String)>, // (job_id, asset_id, label)
    pub ai_last_frame: Option<(String, String, String)>,
    pub ai_frame_picker_slot: u8, // 0=首帧, 1=尾帧

    // HTML 代码动画台状态
    pub html_title: String,
    pub html_code: String,
    pub html_selected_template_id: String,
    pub html_width: u32,
    pub html_height: u32,
    pub html_fps: u32,
    pub html_duration_ms: u64,
    pub html_format: String,
    pub html_transparent: bool,
    pub html_attach_to_project: bool,

    // 导出选项
    pub export_format: String,

    // 内部高精度播放时钟与节流
    playhead_frac_ms: f64,
    last_preview_sent_ms: Option<u64>,
}

impl Default for VideoStudioState {
    fn default() -> Self {
        let starter_tpl = fallback_html_templates().into_iter().next();
        let (tpl_id, tpl_name, tpl_code) = match starter_tpl {
            Some(t) => (t.id, t.name, t.html),
            None => (
                "moonlight-intro".to_owned(),
                "月影星芒片头".to_owned(),
                DEFAULT_HTML_STARTER.to_owned(),
            ),
        };
        Self {
            active_tab: VideoSubTab::Timeline,
            inspector_tab: TimelineInspectorTab::Effects,
            playhead_ms: 0,
            playing: false,
            selected_clip_id: None,
            selected_overlay_id: None,
            selected_audio_id: None,
            notice: String::new(),

            new_project_name: "月下剪辑工程".to_owned(),
            new_project_aspect: 0,
            new_project_fps: 30,

            gallery_import_duration_ms: 3500,
            gallery_import_ken_burns: KenBurnsMotion::ZoomIn,

            synced_clip_id: None,
            edit_effect: VideoEffect::default(),
            edit_transition_kind: VideoTransitionKind::None,
            edit_transition_ms: 500,
            edit_speed: 1.0,
            edit_volume: 1.0,
            edit_ken_burns: KenBurnsMotion::None,
            edit_in_ms: 0,
            edit_out_ms: 3000,
            edit_still_duration_ms: 3500,

            overlay_text: "月下清辉 · 视觉企划".to_owned(),
            overlay_start_ms: 0,
            overlay_end_ms: 3000,
            overlay_x: 0.5,
            overlay_y: 0.84,
            overlay_font_size: 44,
            overlay_style: "subtitle".to_owned(),
            overlay_color: "#F4F2FF".to_owned(),

            ai_profile_id: String::new(),
            ai_model: String::new(),
            ai_protocol: VideoProtocol::Auto,
            ai_prompt: String::new(),
            ai_negative_prompt: String::new(),
            ai_duration_secs: 5,
            ai_aspect_ratio: "16:9".to_owned(),
            ai_fps: 24,
            ai_generate_audio: false,
            ai_attach_to_project: true,
            ai_first_frame: None,
            ai_last_frame: None,
            ai_frame_picker_slot: 0,

            html_title: tpl_name,
            html_code: tpl_code,
            html_selected_template_id: tpl_id,
            html_width: 1280,
            html_height: 720,
            html_fps: 30,
            html_duration_ms: 4000,
            html_format: "mp4".to_owned(),
            html_transparent: false,
            html_attach_to_project: true,

            export_format: "mp4".to_owned(),

            playhead_frac_ms: 0.0,
            last_preview_sent_ms: None,
        }
    }
}

// ─────────────────────────────── 时间计算、JSON 构造与解码工具 ───────────────────────────────

/// 格式化毫秒为工业时间码 `MM:SS.cc`（分:秒.百分秒）。
pub fn format_timecode(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_secs = total_cs / 100;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    format!("{mins:02}:{secs:02}.{cs:02}")
}

/// V1 主轨单个片段在时间线上的真实布局跨度（精确扣除相邻转场重叠）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V1ClipSpan {
    pub clip_idx: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
    pub transition_overlap_ms: u64,
    pub transition_kind: VideoTransitionKind,
}

/// 统一计算 V1 主轨每段的时间线位置与总时长（与后端 `xfade` 重叠扣除规则完全一致：
/// 取前序累计时长 45%、当前段时长 45% 与 2 帧余量的下界，避免前端显示与导出成片时长偏差）。
pub fn compute_v1_layout(clips: &[VideoClipView], fps: u32) -> (Vec<V1ClipSpan>, u64) {
    let mut spans = Vec::with_capacity(clips.len());
    let safe_fps = fps.clamp(10, 60) as f64;
    let two_frames_sec = 2.0 / safe_fps;
    let mut acc_sec = 0.0_f64;

    for (idx, clip) in clips.iter().enumerate() {
        let cur_dur_ms = clip.effective_duration_ms();
        let cur_sec = cur_dur_ms as f64 / 1000.0;
        let tr_kind = VideoTransitionKind::from_slug(&clip.transition_kind);
        let overlap_sec = if idx >= 1
            && tr_kind != VideoTransitionKind::None
            && clip.transition_ms > 0
            && acc_sec > 0.1
            && cur_sec > 0.1
        {
            let requested_sec = clip.transition_ms.clamp(50, 5000) as f64 / 1000.0;
            let cap = (acc_sec * 0.45)
                .min(cur_sec * 0.45)
                .min((acc_sec - two_frames_sec).max(0.0))
                .min((cur_sec - two_frames_sec).max(0.0));
            let t = requested_sec.min(cap);
            if t >= 0.05 { t } else { 0.0 }
        } else {
            0.0
        };

        let start_sec = (acc_sec - overlap_sec).max(0.0);
        let end_sec = start_sec + cur_sec;
        let start_ms = (start_sec * 1000.0).round() as u64;
        let end_ms = (end_sec * 1000.0).round() as u64;
        let overlap_ms = (overlap_sec * 1000.0).round() as u64;

        spans.push(V1ClipSpan {
            clip_idx: idx,
            start_ms,
            end_ms,
            duration_ms: cur_dur_ms,
            transition_overlap_ms: overlap_ms,
            transition_kind: if overlap_ms > 0 {
                tr_kind
            } else {
                VideoTransitionKind::None
            },
        });
        acc_sec = end_sec;
    }

    let total_v1_ms = if clips.is_empty() {
        0
    } else {
        (acc_sec * 1000.0).round().max(1.0) as u64
    };
    (spans, total_v1_ms)
}

/// 计算工程时间线总时长（综合 V1 主轨含转场重叠扣除、T1 字幕轨与 A1 音轨的最大终点）。
pub fn project_total_duration_ms(project: &VideoProjectView) -> u64 {
    let (_, v1_ms) = compute_v1_layout(&project.clips, project.canvas_fps);
    let t1_ms: u64 = project
        .overlays
        .iter()
        .map(|o| o.end_ms)
        .max()
        .unwrap_or(0);
    let a1_ms: u64 = project
        .audio_clips
        .iter()
        .map(|a| a.start_ms.saturating_add(a.duration_ms()))
        .max()
        .unwrap_or(0);
    v1_ms.max(t1_ms).max(a1_ms)
}

/// 查找播放头在 V1 主轨命中的片段索引、片段引用以及片段内的源偏移毫秒（与转场重叠布局一致）。
pub fn clip_at_playhead<'a>(
    project: &'a VideoProjectView,
    playhead_ms: u64,
) -> Option<(usize, &'a VideoClipView, u64)> {
    let (spans, _) = compute_v1_layout(&project.clips, project.canvas_fps);
    let mut matched: Option<&V1ClipSpan> = None;
    for span in &spans {
        if playhead_ms >= span.start_ms && playhead_ms < span.end_ms {
            // 若落在转场重叠区间，优先返回正在入场的后段（或保持最新包含项）
            matched = Some(span);
        }
    }
    let span = matched.or_else(|| spans.last())?;
    let clip = project.clips.get(span.clip_idx)?;
    let rel_timeline = playhead_ms.saturating_sub(span.start_ms).min(span.duration_ms);
    let speed = clip.speed.clamp(0.25, 4.0) as f64;
    let src_offset = clip
        .in_ms
        .saturating_add(((rel_timeline as f64) * speed).round() as u64)
        .min(clip.out_ms);
    Some((span.clip_idx, clip, src_offset))
}

/// 构造 `Trim` 编辑 JSON。
pub fn build_edit_trim(clip_id: &str, start_ms: u64, end_ms: u64) -> Value {
    json!({
        "operation": "trim",
        "clipId": clip_id,
        "startMs": start_ms,
        "endMs": end_ms,
    })
}

/// 构造 `Split` 编辑 JSON。
pub fn build_edit_split(clip_id: &str, at_ms: u64) -> Value {
    json!({
        "operation": "split",
        "clipId": clip_id,
        "atMs": at_ms,
    })
}

/// 构造 `Reorder` 编辑 JSON。
pub fn build_edit_reorder(clip_id: &str, to_index: usize) -> Value {
    json!({
        "operation": "reorder",
        "clipId": clip_id,
        "toIndex": to_index,
    })
}

/// 构造 `Delete` 编辑 JSON。
pub fn build_edit_delete(clip_id: &str) -> Value {
    json!({
        "operation": "delete",
        "clipId": clip_id,
    })
}

/// 构造 `SetEffects` 编辑 JSON。
pub fn build_edit_set_effects(clip_id: &str, effect: &VideoEffect) -> Value {
    json!({
        "operation": "set_effects",
        "clipId": clip_id,
        "effects": effect.clamped(),
    })
}

/// 构造 `SetTransition` 编辑 JSON。
pub fn build_edit_set_transition(clip_id: &str, kind: VideoTransitionKind, duration_ms: u64) -> Value {
    json!({
        "operation": "set_transition",
        "clipId": clip_id,
        "transition": VideoTransition {
            kind,
            duration_ms: duration_ms.clamp(100, 3000),
        },
    })
}

/// 构造 `SetSpeed` 编辑 JSON。
pub fn build_edit_set_speed(clip_id: &str, speed: f32) -> Value {
    json!({
        "operation": "set_speed",
        "clipId": clip_id,
        "speed": speed.clamp(0.25, 4.0),
    })
}

/// 构造 `SetVolume` 编辑 JSON。
pub fn build_edit_set_volume(clip_id: &str, volume: f32) -> Value {
    json!({
        "operation": "set_volume",
        "clipId": clip_id,
        "volume": volume.clamp(0.0, 2.0),
    })
}

/// 构造 `SetKenBurns` 编辑 JSON（字段名与后端 `VideoEdit::SetKenBurns` 严格一致为 `motion`）。
pub fn build_edit_set_ken_burns(clip_id: &str, motion: KenBurnsMotion) -> Value {
    json!({
        "operation": "set_ken_burns",
        "clipId": clip_id,
        "motion": motion,
    })
}

/// 构造 `SetClipDuration` 编辑 JSON（用于静态图/动画片段调整时长）。
pub fn build_edit_set_clip_duration(clip_id: &str, duration_ms: u64) -> Value {
    json!({
        "operation": "set_clip_duration",
        "clipId": clip_id,
        "durationMs": duration_ms.clamp(300, 60_000),
    })
}

/// 构造 `AddOverlay` 编辑 JSON。
pub fn build_edit_add_overlay(overlay: &VideoTextOverlay) -> Value {
    json!({
        "operation": "add_overlay",
        "overlay": overlay,
    })
}

/// 构造 `RemoveOverlay` 编辑 JSON。
pub fn build_edit_remove_overlay(overlay_id: &str) -> Value {
    json!({
        "operation": "remove_overlay",
        "overlayId": overlay_id,
    })
}

/// 构造 `RemoveAudio` 编辑 JSON。
pub fn build_edit_remove_audio(audio_id: &str) -> Value {
    json!({
        "operation": "remove_audio",
        "audioId": audio_id,
    })
}

/// 构造 `SetCanvasSpec` 编辑 JSON（字段名与后端 `VideoEdit::SetCanvasSpec` 严格一致为 `spec`）。
pub fn build_edit_set_canvas_spec(width: u32, height: u32, fps: u32) -> Value {
    json!({
        "operation": "set_canvas_spec",
        "spec": VideoCanvasSpec { width, height, fps },
    })
}

/// 从 Core `/api/v1/video/projects` 响应解析工程列表（兼容 `{ data: [...] }` / `{ data: { projects: [...] } }` / 裸数组）。
pub fn parse_projects_json(body: &Value) -> Vec<VideoProjectView> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("projects").and_then(Value::as_array));
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter().filter_map(parse_project_json).collect()
}

/// 解析单个工程对象 JSON。
pub fn parse_project_json(val: &Value) -> Option<VideoProjectView> {
    let root = val.get("data").filter(|d| d.is_object()).unwrap_or(val);
    let root = root.get("project").filter(|p| p.is_object()).unwrap_or(root);
    let id = root
        .get("id")
        .or_else(|| root.get("projectId"))
        .and_then(Value::as_str)?
        .to_owned();
    let name = root
        .get("name")
        .or_else(|| root.get("title"))
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_owned();
    let updated_at = root
        .get("updatedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let zoom = root.get("zoom").and_then(Value::as_f64).unwrap_or(60.0) as f32;
    let canvas = root.get("canvas");
    let canvas_width = canvas
        .and_then(|c| c.get("width"))
        .or_else(|| root.get("canvasWidth"))
        .and_then(Value::as_u64)
        .unwrap_or(1280) as u32;
    let canvas_height = canvas
        .and_then(|c| c.get("height"))
        .or_else(|| root.get("canvasHeight"))
        .and_then(Value::as_u64)
        .unwrap_or(720) as u32;
    let canvas_fps = canvas
        .and_then(|c| c.get("fps"))
        .or_else(|| root.get("canvasFps"))
        .and_then(Value::as_u64)
        .unwrap_or(30) as u32;

    let clips = root
        .get("clips")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().enumerate().map(|(i, c)| parse_clip_json(i, c)).collect())
        .unwrap_or_default();

    let overlays = root
        .get("overlays")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_overlay_json).collect())
        .unwrap_or_default();

    let audio_clips = root
        .get("audioClips")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_audio_clip_json).collect())
        .unwrap_or_default();

    Some(VideoProjectView {
        id,
        name,
        updated_at,
        zoom,
        canvas_width,
        canvas_height,
        canvas_fps,
        clips,
        overlays,
        audio_clips,
    })
}

fn parse_clip_json(idx: usize, c: &Value) -> VideoClipView {
    let id = c
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("clip-{}", idx + 1));
    let media_id = c
        .get("mediaId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let name = c
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("片段 {}", idx + 1));
    let kind = c
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("video")
        .to_owned();
    let in_ms = c
        .get("inMs")
        .or_else(|| c.get("startMs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let source_duration_ms = c
        .get("sourceDurationMs")
        .or_else(|| c.get("durationMs"))
        .and_then(Value::as_u64)
        .unwrap_or(4000);
    let out_ms = c
        .get("outMs")
        .or_else(|| c.get("endMs"))
        .and_then(Value::as_u64)
        .unwrap_or(source_duration_ms.max(in_ms + 500));
    let speed = c.get("speed").and_then(Value::as_f64).unwrap_or(1.0) as f32;
    let volume = c.get("volume").and_then(Value::as_f64).unwrap_or(1.0) as f32;

    let eff = c.get("effects");
    let preset = eff
        .and_then(|e| e.get("preset"))
        .or_else(|| c.get("preset"))
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_owned();
    let brightness = eff
        .and_then(|e| e.get("brightness"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let contrast = eff
        .and_then(|e| e.get("contrast"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;
    let saturation = eff
        .and_then(|e| e.get("saturation"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;
    let blur = eff
        .and_then(|e| e.get("blur"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let vignette = eff
        .and_then(|e| e.get("vignette"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let sharpen = eff
        .and_then(|e| e.get("sharpen"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0) as f32;
    let flip_h = eff
        .and_then(|e| e.get("flipH"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let flip_v = eff
        .and_then(|e| e.get("flipV"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let tr = c.get("transitionIn").or_else(|| c.get("transition"));
    let transition_kind = tr
        .and_then(|t| t.get("kind"))
        .or_else(|| c.get("transitionKind"))
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_owned();
    let transition_ms = tr
        .and_then(|t| t.get("durationMs"))
        .or_else(|| c.get("transitionMs"))
        .and_then(Value::as_u64)
        .unwrap_or(500);
    let ken_burns = c
        .get("kenBurns")
        .and_then(Value::as_str)
        .unwrap_or("none")
        .to_owned();

    VideoClipView {
        id,
        media_id,
        name,
        kind,
        source_duration_ms,
        in_ms,
        out_ms,
        speed,
        volume,
        preset,
        brightness,
        contrast,
        saturation,
        blur,
        vignette,
        sharpen,
        flip_h,
        flip_v,
        transition_kind,
        transition_ms,
        ken_burns,
    }
}

fn parse_overlay_json(o: &Value) -> Option<OverlayView> {
    let id = o.get("id").and_then(Value::as_str)?.to_owned();
    let text = o.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
    let start_ms = o.get("startMs").and_then(Value::as_u64).unwrap_or(0);
    let end_ms = o
        .get("endMs")
        .and_then(Value::as_u64)
        .unwrap_or(start_ms + 2500);
    let x_ratio = o.get("xRatio").and_then(Value::as_f64).unwrap_or(0.5) as f32;
    let y_ratio = o.get("yRatio").and_then(Value::as_f64).unwrap_or(0.84) as f32;
    let font_size = o.get("fontSize").and_then(Value::as_u64).unwrap_or(44) as u32;
    let color = o
        .get("color")
        .and_then(Value::as_str)
        .unwrap_or("#F4F2FF")
        .to_owned();
    let style = o
        .get("style")
        .and_then(Value::as_str)
        .unwrap_or("subtitle")
        .to_owned();
    Some(OverlayView {
        id,
        text,
        start_ms,
        end_ms,
        x_ratio,
        y_ratio,
        font_size,
        color,
        style,
    })
}

fn parse_audio_clip_json(a: &Value) -> Option<AudioClipView> {
    let id = a.get("id").and_then(Value::as_str)?.to_owned();
    let media_id = a
        .get("mediaId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let name = a
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("背景音轨")
        .to_owned();
    let start_ms = a.get("startMs").and_then(Value::as_u64).unwrap_or(0);
    let in_ms = a.get("inMs").and_then(Value::as_u64).unwrap_or(0);
    let out_ms = a
        .get("outMs")
        .or_else(|| a.get("sourceDurationMs"))
        .and_then(Value::as_u64)
        .unwrap_or(in_ms + 5000);
    let volume = a.get("volume").and_then(Value::as_f64).unwrap_or(1.0) as f32;
    let fade_in_ms = a.get("fadeInMs").and_then(Value::as_u64).unwrap_or(0);
    let fade_out_ms = a.get("fadeOutMs").and_then(Value::as_u64).unwrap_or(0);
    Some(AudioClipView {
        id,
        media_id,
        name,
        start_ms,
        in_ms,
        out_ms,
        volume,
        fade_in_ms,
        fade_out_ms,
    })
}

/// 从 Core `/api/v1/video/html-animation/templates` 解析内置动画模板列表。
pub fn parse_html_templates_json(body: &Value) -> Vec<HtmlTemplateView> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("templates").and_then(Value::as_array));
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|v| {
            serde_json::from_value::<HtmlAnimationTemplate>(v.clone())
                .ok()
                .map(HtmlTemplateView::from)
        })
        .collect()
}

/// 解析 Core `/api/v1/video/hardware` 响应 -> `(displayName, hardwareAccelerated)`。
pub fn parse_video_hardware_json(body: &Value) -> Option<(String, bool)> {
    let data = body.get("data").unwrap_or(body);
    let display = data
        .get("displayName")
        .or_else(|| data.get("activeEncoder"))
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if display.is_empty() {
        return None;
    }
    let accelerated = data
        .get("hardwareAccelerated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some((display, accelerated))
}

/// 解析 Core `/api/v1/video/presets` 响应中的一键导演风格包列表。
pub fn parse_director_presets_json(body: &Value) -> Vec<DirectorPresetView> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("presets").and_then(Value::as_array));
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter().filter_map(parse_single_director_preset).collect()
}

fn parse_single_director_preset(v: &Value) -> Option<DirectorPresetView> {
    let id = v.get("id").and_then(Value::as_str)?.to_owned();
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_owned();
    let tagline = v
        .get("tagline")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let description = v
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let accent_color = v
        .get("accentColor")
        .and_then(Value::as_str)
        .unwrap_or("#8EA6FF")
        .to_owned();

    let effects = v
        .get("effects")
        .and_then(|e| serde_json::from_value::<VideoEffect>(e.clone()).ok())
        .map(|e| e.clamped())
        .unwrap_or_default();

    let tr = v.get("transition");
    let tr_kind = tr
        .and_then(|t| t.get("kind"))
        .and_then(Value::as_str)
        .map(VideoTransitionKind::from_slug)
        .unwrap_or(VideoTransitionKind::Dissolve);
    let tr_ms = tr
        .and_then(|t| t.get("durationMs"))
        .and_then(Value::as_u64)
        .unwrap_or(500)
        .clamp(100, 3000);

    let ken_burns = v
        .get("kenBurns")
        .and_then(Value::as_str)
        .map(KenBurnsMotion::from_slug)
        .unwrap_or(KenBurnsMotion::ZoomIn);
    let default_speed = v
        .get("defaultSpeed")
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;

    let ts = v.get("textStyle");
    let text_style = DirectorTextStyleView {
        style: ts
            .and_then(|t| t.get("style"))
            .and_then(Value::as_str)
            .unwrap_or("subtitle")
            .to_owned(),
        color: ts
            .and_then(|t| t.get("color"))
            .and_then(Value::as_str)
            .unwrap_or("#F4F2FF")
            .to_owned(),
        bg_color: ts
            .and_then(|t| t.get("bgColor"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        font_size: ts
            .and_then(|t| t.get("fontSize"))
            .and_then(Value::as_u64)
            .unwrap_or(44) as u32,
        y_ratio: ts
            .and_then(|t| t.get("yRatio"))
            .and_then(Value::as_f64)
            .unwrap_or(0.84) as f32,
    };

    let recommended_template_id = v
        .get("recommendedTemplateId")
        .and_then(Value::as_str)
        .map(str::to_owned);

    Some(DirectorPresetView {
        id,
        name,
        tagline,
        description,
        accent_color,
        effects,
        transition: VideoTransition {
            kind: tr_kind,
            duration_ms: tr_ms,
        },
        ken_burns,
        default_speed: default_speed.clamp(0.25, 4.0),
        text_style,
        recommended_template_id,
    })
}

/// 后端尚未返回时的本地 5 套一键导演风格包兜底（与后端 `video_presets.rs` 保持一致）。
pub fn fallback_director_presets() -> Vec<DirectorPresetView> {
    vec![
        DirectorPresetView {
            id: "moonlight-cinema".to_owned(),
            name: "月下映画".to_owned(),
            tagline: "冷月蓝紫 · 柔光叠化 · 缓慢推镜".to_owned(),
            description: "月光青紫电影色调搭配柔光叠化与轻微暗角，适合国风、氛围感与叙事短片。".to_owned(),
            accent_color: "#8EA6FF".to_owned(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Moonlight,
                brightness: 0.02,
                contrast: 1.08,
                saturation: 1.06,
                blur: 0.0,
                vignette: 0.34,
                sharpen: 0.25,
                flip_h: false,
                flip_v: false,
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::Dissolve,
                duration_ms: 650,
            },
            ken_burns: KenBurnsMotion::ZoomIn,
            default_speed: 1.0,
            text_style: DirectorTextStyleView {
                style: "title".to_owned(),
                color: "#F4F2FF".to_owned(),
                bg_color: None,
                font_size: 52,
                y_ratio: 0.82,
            },
            recommended_template_id: Some("moonlight-intro".to_owned()),
        },
        DirectorPresetView {
            id: "cyber-pulse".to_owned(),
            name: "赛博脉冲".to_owned(),
            tagline: "高反差霓虹 · 擦除快切 · 动感节拍".to_owned(),
            description: "高对比霓虹赛博色调配快速向左擦除转场与轻微锐化，适合科技新品与快节奏卡点。".to_owned(),
            accent_color: "#C084FC".to_owned(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Cyber,
                brightness: 0.04,
                contrast: 1.24,
                saturation: 1.28,
                blur: 0.0,
                vignette: 0.28,
                sharpen: 0.55,
                flip_h: false,
                flip_v: false,
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::WipeLeft,
                duration_ms: 320,
            },
            ken_burns: KenBurnsMotion::ZoomOut,
            default_speed: 1.05,
            text_style: DirectorTextStyleView {
                style: "kinetic".to_owned(),
                color: "#E8D7FF".to_owned(),
                bg_color: None,
                font_size: 54,
                y_ratio: 0.78,
            },
            recommended_template_id: Some("cyber-title-burst".to_owned()),
        },
        DirectorPresetView {
            id: "film-vlog".to_owned(),
            name: "电影青橙".to_owned(),
            tagline: "Teal & Orange · 推镜转场 · 旅拍叙事".to_owned(),
            description: "经典电影青橙分离色调配平滑推镜转场与柔和摇镜，轻松获得大片级旅拍质感。".to_owned(),
            accent_color: "#5EEAD4".to_owned(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Cinematic,
                brightness: 0.01,
                contrast: 1.14,
                saturation: 1.12,
                blur: 0.0,
                vignette: 0.24,
                sharpen: 0.30,
                flip_h: false,
                flip_v: false,
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::ZoomIn,
                duration_ms: 480,
            },
            ken_burns: KenBurnsMotion::PanRight,
            default_speed: 1.0,
            text_style: DirectorTextStyleView {
                style: "subtitle".to_owned(),
                color: "#F8FAFC".to_owned(),
                bg_color: Some("#101424CC".to_owned()),
                font_size: 42,
                y_ratio: 0.86,
            },
            recommended_template_id: Some("chapter-transition-card".to_owned()),
        },
        DirectorPresetView {
            id: "vintage-archive".to_owned(),
            name: "复古胶片".to_owned(),
            tagline: "暖琥珀胶卷 · 黑场淡化 · 怀旧纪实".to_owned(),
            description: "复古暖色胶片质感与优雅黑场淡入淡出，赋予静图与日常记录温柔的时光滤镜。".to_owned(),
            accent_color: "#F0C878".to_owned(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Vintage,
                brightness: 0.02,
                contrast: 1.06,
                saturation: 0.92,
                blur: 0.0,
                vignette: 0.42,
                sharpen: 0.12,
                flip_h: false,
                flip_v: false,
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::Fade,
                duration_ms: 600,
            },
            ken_burns: KenBurnsMotion::PanLeft,
            default_speed: 0.95,
            text_style: DirectorTextStyleView {
                style: "badge".to_owned(),
                color: "#FFF7E6".to_owned(),
                bg_color: Some("#2B1F16CC".to_owned()),
                font_size: 40,
                y_ratio: 0.84,
            },
            recommended_template_id: Some("ending-credit-roll".to_owned()),
        },
        DirectorPresetView {
            id: "monochrome-art".to_owned(),
            name: "黑白银盐".to_owned(),
            tagline: "高质感黑白 · 光圈展开 · 极简艺展".to_owned(),
            description: "高反差银盐黑白影调与光圈展开转场，突出构图线条、人物情绪与高级艺术氛围。".to_owned(),
            accent_color: "#CBD5E1".to_owned(),
            effects: VideoEffect {
                preset: VideoFilterPreset::Bw,
                brightness: 0.0,
                contrast: 1.28,
                saturation: 0.0,
                blur: 0.0,
                vignette: 0.46,
                sharpen: 0.35,
                flip_h: false,
                flip_v: false,
            },
            transition: VideoTransition {
                kind: VideoTransitionKind::CircleOpen,
                duration_ms: 560,
            },
            ken_burns: KenBurnsMotion::ZoomIn,
            default_speed: 0.92,
            text_style: DirectorTextStyleView {
                style: "title".to_owned(),
                color: "#FFFFFF".to_owned(),
                bg_color: None,
                font_size: 48,
                y_ratio: 0.82,
            },
            recommended_template_id: Some("kinetic-quote-card".to_owned()),
        },
    ]
}

// ─────────────────────────────── 主绘制入口 ───────────────────────────────

/// 绘制「四合一月下视频工坊」完整桌面界面，返回需要宿主异步执行的外部动作列表。
pub fn draw_video_studio(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
) -> Vec<VideoStudioAction> {
    let mut actions = Vec::new();

    let current_project = resolve_current_project(ctx);

    // 若 AI 视频生成台的渠道尚未选定，自动落到首个可用渠道
    if state.ai_profile_id.is_empty() {
        if let Some(first) = ctx.profiles.first() {
            state.ai_profile_id = first.id.to_owned();
            if state.ai_model.is_empty() {
                state.ai_model = first.default_model.to_owned();
            }
        }
    }

    // 实时播放推进引擎（仅在多轨剪辑台且处于播放态时按真实 dt 60fps 丝滑推进，绝不向控制面狂塞抽帧 HTTP）
    if state.active_tab != VideoSubTab::Timeline {
        state.playing = false;
    }
    if state.active_tab == VideoSubTab::Timeline && state.playing {
        if let Some(project) = current_project {
            let total = project_total_duration_ms(project);
            if total == 0 {
                state.playing = false;
                state.playhead_frac_ms = 0.0;
            } else {
                let dt_s = ui.ctx().input(|i| i.stable_dt).clamp(0.001, 0.05) as f64;
                let base_ms = if (state.playhead_frac_ms - state.playhead_ms as f64).abs() > 2.0 {
                    state.playhead_ms as f64
                } else {
                    state.playhead_frac_ms
                };
                let next_f = base_ms + dt_s * 1000.0;
                if next_f >= total as f64 {
                    state.playhead_ms = 0;
                    state.playhead_frac_ms = 0.0;
                    state.playing = false;
                } else {
                    state.playhead_frac_ms = next_f;
                    state.playhead_ms = next_f.round() as u64;
                }
                ui.ctx().request_repaint();
            }
        } else {
            state.playing = false;
            state.playhead_frac_ms = 0.0;
        }
    } else {
        state.playhead_frac_ms = state.playhead_ms as f64;
    }

    // 1. 顶部 Moonlight 导航栏（4 枚子工作台胶囊 + 工程摘要与快速刷新）
    draw_studio_header(ui, state, ctx, current_project, &mut actions);

    // 可选顶部状态条
    let banner_text = ctx
        .status_banner
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!state.notice.trim().is_empty()).then_some(state.notice.as_str()));
    if let Some(msg) = banner_text {
        ui.add_space(4.0);
        let mut clear_local = false;
        theme::glass_sunken()
            .inner_margin(Margin::symmetric(12, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (sr, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    theme::sparkle(ui.painter(), sr.center(), 4.5, theme::ACCENT);
                    ui.label(RichText::new(msg).size(theme::text::CAPTION).color(theme::DIM));
                    if ctx.status_banner.is_none() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("关闭")
                                            .size(theme::text::MICRO)
                                            .color(theme::FAINT),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                clear_local = true;
                            }
                        });
                    }
                });
            });
        if clear_local {
            state.notice.clear();
        }
    }

    ui.add_space(8.0);

    // 2. 分派到四大子工作台
    match state.active_tab {
        VideoSubTab::Timeline => {
            draw_timeline_workspace(ui, state, ctx, current_project, &mut actions);
        }
        VideoSubTab::AiVideo => {
            draw_ai_video_workspace(ui, state, ctx, current_project, &mut actions);
        }
        VideoSubTab::HtmlMotion => {
            draw_html_motion_workspace(ui, state, ctx, current_project, &mut actions);
        }
        VideoSubTab::ExportHub => {
            draw_export_hub_workspace(ui, state, ctx, current_project, &mut actions);
        }
    }

    actions
}

fn resolve_current_project<'a>(ctx: &'a VideoStudioContext<'a>) -> Option<&'a VideoProjectView> {
    if let Some(sel) = ctx.selected_project_id {
        if let Some(found) = ctx.projects.iter().find(|p| p.id == sel) {
            return Some(found);
        }
    }
    ctx.projects.first()
}

// ─────────────────────────────── 顶部四合一导航栏 ───────────────────────────────

fn draw_studio_header(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::symmetric(14, 9))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);

                let (sr, _) = ui.allocate_exact_size(vec2(16.0, 26.0), Sense::hover());
                theme::sparkle(ui.painter(), sr.center(), 6.2, theme::LAVENDER);
                ui.label(
                    RichText::new("月下视频工坊")
                        .size(theme::text::TITLE)
                        .strong()
                        .color(theme::INK),
                );
                ui.add_space(6.0);

                for tab in VideoSubTab::ALL {
                    let selected = state.active_tab == tab;
                    if theme::pill_button(ui, tab.label(), selected, vec2(106.0, 30.0)).clicked() {
                        state.active_tab = tab;
                        if tab == VideoSubTab::HtmlMotion && ctx.html_templates.is_empty() {
                            actions.push(VideoStudioAction::LoadHtmlTemplates);
                        }
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::pill_button(ui, "刷新工程", false, vec2(74.0, 28.0)).clicked() {
                        actions.push(VideoStudioAction::RefreshProjects);
                    }
                    if let Some(hw_name) = ctx.hw_display_name {
                        let hw_col = if ctx.hw_accelerated {
                            theme::OK
                        } else {
                            theme::DIM
                        };
                        let badge_text = if ctx.hw_accelerated {
                            format!("⚡ {hw_name}")
                        } else {
                            hw_name.to_owned()
                        };
                        theme::glass_sunken()
                            .inner_margin(Margin::symmetric(8, 3))
                            .stroke(Stroke::new(
                                1.0,
                                if ctx.hw_accelerated {
                                    Color32::from_rgba_unmultiplied(110, 224, 190, 118)
                                } else {
                                    theme::EDGE
                                },
                            ))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(badge_text)
                                        .size(10.5)
                                        .strong()
                                        .color(hw_col),
                                );
                            });
                    }
                    if let Some(project) = current_project {
                        let total = project_total_duration_ms(project);
                        ui.label(
                            RichText::new(format!(
                                "{} · {}×{} {}fps · {}",
                                truncate_chars(&project.name, 14),
                                project.canvas_width,
                                project.canvas_height,
                                project.canvas_fps,
                                format_timecode(total)
                            ))
                            .size(theme::text::CAPTION)
                            .color(theme::DIM),
                        );
                    } else {
                        ui.label(
                            RichText::new("尚未创建视频工程")
                                .size(theme::text::CAPTION)
                                .color(theme::FAINT),
                        );
                    }
                });
            });
        });
    theme::refract_after(ui, inner.response.rect);
}

// ─────────────────────────────── 1. 多轨剪辑台（Timeline） ───────────────────────────────

fn draw_timeline_workspace(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    actions: &mut Vec<VideoStudioAction>,
) {
    // 若当前选中片段已不在工程中，自动切到首个片段
    if let Some(project) = current_project {
        let valid = state
            .selected_clip_id
            .as_deref()
            .is_some_and(|cid| project.clips.iter().any(|c| c.id == cid));
        if !valid {
            state.selected_clip_id = project.clips.first().map(|c| c.id.clone());
        }
        if let Some(sel_id) = state.selected_clip_id.as_deref() {
            if state.synced_clip_id.as_deref() != Some(sel_id) {
                if let Some(clip) = project.clips.iter().find(|c| c.id == sel_id) {
                    sync_inspector_from_clip(state, clip);
                }
            }
        }
    } else {
        state.selected_clip_id = None;
        state.synced_clip_id = None;
    }

    let total_w = ui.available_width();
    let total_h = ui.available_height().max(520.0);
    let timeline_h = 204.0_f32;
    let upper_h = (total_h - timeline_h - 10.0).max(296.0);
    let gap = 10.0_f32;
    let left_w = 218.0_f32.min((total_w * 0.22).max(190.0));
    let right_w = 308.0_f32.min((total_w * 0.30).max(252.0));
    let center_w = (total_w - left_w - right_w - gap * 2.0).max(240.0);

    // ── 上半三区：工程与素材库 | 玄青暗房监视器 | 调色/转场/花字检视器 ──
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        ui.allocate_ui_with_layout(
            vec2(left_w, upper_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_timeline_left_panel(ui, state, ctx, current_project, upper_h, actions);
            },
        );

        ui.allocate_ui_with_layout(
            vec2(center_w, upper_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_timeline_monitor(ui, state, ctx, current_project, upper_h, actions);
            },
        );

        ui.allocate_ui_with_layout(
            vec2(right_w, upper_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_timeline_inspector(ui, state, ctx, current_project, upper_h, actions);
            },
        );
    });

    ui.add_space(10.0);

    // ── 底部全宽：工业多轨 NLE 时间线（V1 / T1 / A1 + 可拖拽发光播放头） ──
    draw_nle_multitrack(ui, state, ctx, current_project, timeline_h, actions);
}

fn sync_inspector_from_clip(state: &mut VideoStudioState, clip: &VideoClipView) {
    state.synced_clip_id = Some(clip.id.clone());
    state.edit_effect = clip.to_effect();
    state.edit_transition_kind = VideoTransitionKind::from_slug(&clip.transition_kind);
    state.edit_transition_ms = clip.transition_ms.clamp(100, 3000);
    state.edit_speed = clip.speed.clamp(0.25, 4.0);
    state.edit_volume = clip.volume.clamp(0.0, 2.0);
    state.edit_ken_burns = KenBurnsMotion::from_slug(&clip.ken_burns);
    state.edit_in_ms = clip.in_ms;
    state.edit_out_ms = clip.out_ms.max(clip.in_ms + 200);
    state.edit_still_duration_ms = clip.out_ms.saturating_sub(clip.in_ms).clamp(500, 30_000);
}

/// 左上（218px）：工程管理 + 本地音视频上传 + 图库作品快速加入时间线。
fn draw_timeline_left_panel(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    height: f32,
    actions: &mut Vec<VideoStudioAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_height((height - 20.0).max(240.0));
            egui::ScrollArea::vertical()
                .id_salt("video_timeline_left_scroll")
                .max_height((height - 22.0).max(220.0))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // 工程选择与新建
                    ui.label(
                        RichText::new("工程与素材库")
                            .size(theme::text::CAPTION)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.add_space(4.0);

                    if !ctx.projects.is_empty() {
                        let cur_name = current_project
                            .map(|p| truncate_chars(&p.name, 14))
                            .unwrap_or_else(|| "请选择工程".to_owned());
                        egui::ComboBox::from_id_salt("video_project_selector")
                            .selected_text(RichText::new(cur_name).size(11.5))
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for p in ctx.projects {
                                    let sel = current_project.is_some_and(|c| c.id == p.id);
                                    if ui
                                        .selectable_label(sel, truncate_chars(&p.name, 20))
                                        .clicked()
                                    {
                                        actions.push(VideoStudioAction::SelectProject {
                                            id: p.id.clone(),
                                        });
                                        state.playhead_ms = 0;
                                        state.playing = false;
                                    }
                                }
                            });
                        ui.add_space(5.0);
                    }

                    // 紧凑新建工程行
                    theme::glass_sunken()
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut state.new_project_name)
                                    .hint_text("输入新工程名称")
                                    .background_color(Color32::TRANSPARENT)
                                    .text_color(theme::INK)
                                    .frame(false)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for (idx, lbl) in [(0usize, "16:9"), (1, "9:16"), (2, "1:1")] {
                            if theme::pill_button(
                                ui,
                                lbl,
                                state.new_project_aspect == idx,
                                vec2(38.0, 22.0),
                            )
                            .clicked()
                            {
                                state.new_project_aspect = idx;
                            }
                        }
                        if theme::pill_button(ui, "+ 新建", true, vec2(52.0, 22.0)).clicked() {
                            let name = state.new_project_name.trim();
                            let final_name = if name.is_empty() {
                                "月下剪辑工程".to_owned()
                            } else {
                                name.to_owned()
                            };
                            let (w, h) = aspect_to_dims(state.new_project_aspect);
                            actions.push(VideoStudioAction::CreateProject {
                                name: final_name,
                                width: w,
                                height: h,
                                fps: state.new_project_fps,
                            });
                            state.notice = format!("正在创建 {w}×{h} 视频工程…");
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // 本地音视频导入
                    ui.label(
                        RichText::new("导入本地素材")
                            .size(11.0)
                            .strong()
                            .color(theme::ACCENT),
                    );
                    ui.add_space(4.0);
                    let has_proj = current_project.is_some();
                    if ui
                        .add_enabled(
                            has_proj,
                            egui::Button::new(
                                RichText::new("+ 上传本地视频")
                                    .size(11.5)
                                    .color(if has_proj { theme::INK } else { theme::FAINT }),
                            )
                            .min_size(vec2(ui.available_width(), 26.0)),
                        )
                        .clicked()
                    {
                        if let Some(proj) = current_project {
                            if let Some(file) = rfd::FileDialog::new()
                                .add_filter(
                                    "本地视频素材",
                                    &["mp4", "mov", "mkv", "webm", "avi", "m4v"],
                                )
                                .pick_file()
                            {
                                actions.push(VideoStudioAction::UploadLocalVideo {
                                    project_id: proj.id.clone(),
                                    file,
                                });
                                state.notice = "正在上传本地视频并挂入 V1 主轨…".to_owned();
                            }
                        }
                    }
                    ui.add_space(4.0);
                    if ui
                        .add_enabled(
                            has_proj,
                            egui::Button::new(
                                RichText::new("+ 上传 BGM 音频")
                                    .size(11.5)
                                    .color(if has_proj { theme::OK } else { theme::FAINT }),
                            )
                            .min_size(vec2(ui.available_width(), 26.0)),
                        )
                        .clicked()
                    {
                        if let Some(proj) = current_project {
                            if let Some(file) = rfd::FileDialog::new()
                                .add_filter("音频文件", &["mp3", "wav", "aac", "m4a", "flac", "ogg"])
                                .pick_file()
                            {
                                actions.push(VideoStudioAction::UploadLocalAudio {
                                    project_id: proj.id.clone(),
                                    file,
                                });
                                state.notice = "正在上传音频并挂入 A1 音轨…".to_owned();
                            }
                        }
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // 图库作品直达时间线
                    ui.label(
                        RichText::new(format!("图库作品直导（{}）", ctx.gallery.len()))
                            .size(11.0)
                            .strong()
                            .color(theme::LAVENDER),
                    );
                    ui.add_space(4.0);

                    // 静态图入轨默认时长与运镜
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("时长").size(10.0).color(theme::FAINT));
                        let mut secs = (state.gallery_import_duration_ms as f32) / 1000.0;
                        if ui
                            .add(
                                egui::DragValue::new(&mut secs)
                                    .speed(0.1)
                                    .range(0.5..=15.0)
                                    .suffix("s")
                                    .max_decimals(1),
                            )
                            .changed()
                        {
                            state.gallery_import_duration_ms =
                                (secs * 1000.0).round().clamp(500.0, 15_000.0) as u64;
                        }
                        egui::ComboBox::from_id_salt("gallery_import_kb")
                            .selected_text(
                                RichText::new(state.gallery_import_ken_burns.label()).size(10.0),
                            )
                            .width(66.0)
                            .show_ui(ui, |ui| {
                                for kb in KenBurnsMotion::ALL {
                                    ui.selectable_value(
                                        &mut state.gallery_import_ken_burns,
                                        kb,
                                        kb.label(),
                                    );
                                }
                            });
                    });
                    ui.add_space(6.0);

                    if ctx.gallery.is_empty() {
                        ui.label(
                            RichText::new("图库暂无作品，先去生图或设计画板生成后即可一键入轨。")
                                .size(10.5)
                                .color(theme::FAINT),
                        );
                    } else {
                        for item in ctx.gallery.iter().take(24) {
                            let row_w = ui.available_width();
                            let (row_rect, _) =
                                ui.allocate_exact_size(vec2(row_w, 44.0), Sense::hover());
                            let painter = ui.painter().clone();
                            painter.rect_filled(row_rect, CornerRadius::same(8), theme::GLASS_LO);
                            painter.rect_stroke(
                                row_rect,
                                CornerRadius::same(8),
                                Stroke::new(1.0, theme::EDGE),
                                StrokeKind::Inside,
                            );

                            let thumb_r =
                                Rect::from_min_size(row_rect.min + vec2(4.0, 4.0), vec2(36.0, 36.0));
                            if let Some(tex) = item.texture {
                                theme::paint_rounded_image(
                                    &painter,
                                    tex.id(),
                                    thumb_r,
                                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                    6,
                                    theme::GLASS_LO,
                                );
                            } else {
                                painter.rect_filled(
                                    thumb_r,
                                    CornerRadius::same(6),
                                    Color32::from_rgb(28, 30, 58),
                                );
                            }

                            let btn_r = Rect::from_min_size(
                                pos2(row_rect.right() - 56.0, row_rect.top() + 10.0),
                                vec2(50.0, 24.0),
                            );
                            let btn_resp = ui.interact(
                                btn_r,
                                ui.id().with(("gal_add_tl", item.job_id, item.asset_id)),
                                if has_proj { Sense::click() } else { Sense::hover() },
                            );
                            let btn_fill = if !has_proj {
                                Color32::from_rgba_unmultiplied(40, 40, 68, 120)
                            } else if btn_resp.hovered() {
                                Color32::from_rgba_unmultiplied(150, 146, 250, 165)
                            } else {
                                Color32::from_rgba_unmultiplied(128, 134, 240, 118)
                            };
                            painter.rect_filled(btn_r, CornerRadius::same(6), btn_fill);
                            painter.text(
                                btn_r.center(),
                                egui::Align2::CENTER_CENTER,
                                "+ 入轨",
                                FontId::proportional(10.0),
                                if has_proj { theme::INK } else { theme::FAINT },
                            );

                            let txt_clip = Rect::from_min_max(
                                pos2(thumb_r.right() + 6.0, row_rect.top() + 4.0),
                                pos2(btn_r.left() - 4.0, row_rect.bottom() - 4.0),
                            );
                            let cp = painter.with_clip_rect(txt_clip);
                            cp.text(
                                pos2(txt_clip.left(), txt_clip.top() + 2.0),
                                egui::Align2::LEFT_TOP,
                                truncate_chars(item.label, 10),
                                FontId::proportional(10.5),
                                theme::INK,
                            );
                            let kind_txt = if item.media_type.starts_with("video/") {
                                "视频"
                            } else {
                                "图片"
                            };
                            cp.text(
                                pos2(txt_clip.left(), txt_clip.top() + 19.0),
                                egui::Align2::LEFT_TOP,
                                kind_txt,
                                FontId::proportional(9.5),
                                theme::FAINT,
                            );

                            if has_proj && btn_resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if has_proj && btn_resp.clicked() {
                                if let Some(proj) = current_project {
                                    actions.push(VideoStudioAction::ImportGalleryToProject {
                                        project_id: proj.id.clone(),
                                        job_id: item.job_id.to_owned(),
                                        asset_id: item.asset_id.to_owned(),
                                        duration_ms: state.gallery_import_duration_ms,
                                        ken_burns: state.gallery_import_ken_burns.slug().to_owned(),
                                    });
                                    state.notice = format!(
                                        "已将「{}」加入 V1 主轨",
                                        truncate_chars(item.label, 14)
                                    );
                                }
                            }
                            ui.add_space(4.0);
                        }
                    }
                });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn clip_preview_uv(clip: &VideoClipView, progress: f32) -> Rect {
    if clip.kind == "image" {
        crate::motion::ken_burns_uv(&clip.ken_burns, progress)
    } else {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    }
}

/// 解析某个 V1 片段在指定时间点的 GPU 纹理句柄（返回 `TextureHandle` 克隆以保持显存引用存活）。
fn resolve_clip_texture_handle(
    ctx: &VideoStudioContext<'_>,
    clip: &VideoClipView,
    timeline_ms: u64,
    allow_monitor_fallback: bool,
) -> Option<egui::TextureHandle> {
    let is_image = clip.kind == "image";
    if let Some(engine) = ctx.preview_engine {
        if let Some(handle) = engine.resolve_clip_texture(&clip.id, is_image, timeline_ms) {
            return Some(handle);
        }
    }
    if let Some(tex) = ctx.gallery.iter().find_map(|g| {
        let matched = !clip.media_id.is_empty()
            && (g.asset_id == clip.media_id
                || format!("{}:{}", g.job_id, g.asset_id) == clip.media_id);
        if matched { g.texture } else { None }
    }) {
        return Some(tex.clone());
    }
    if allow_monitor_fallback {
        if let Some(tex) = ctx.monitor_texture {
            return Some(tex.clone());
        }
    }
    None
}

/// 若本地帧环未缓存目标时间点，向独立预览引擎发射 Latest-Wins 补帧（绝不阻塞控制面队列）。
fn maybe_request_scrub_frame(
    ctx: &VideoStudioContext<'_>,
    project: &VideoProjectView,
    at_ms: u64,
    actions: &mut Vec<VideoStudioAction>,
) {
    if project.clips.is_empty() {
        return;
    }
    if let Some(engine) = ctx.preview_engine {
        if engine.has_frame_near(at_ms, 120) {
            return;
        }
    }
    actions.push(VideoStudioAction::RequestScrubFrame {
        project_id: project.id.clone(),
        at_ms,
    });
}

/// 中上（1fr）：玄青暗房监视器 + 60fps 纯 GPU 实时转场/运镜合成 + 性能状态徽章 + 走带控制栏。
fn draw_timeline_monitor(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    height: f32,
    actions: &mut Vec<VideoStudioAction>,
) {
    let inner = theme::glass_raised()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_height((height - 20.0).max(240.0));
            let controls_h = 44.0_f32;
            let stage_h = (height - controls_h - 32.0).max(170.0);
            let stage_w = ui.available_width();
            let (stage_rect, _) = ui.allocate_exact_size(vec2(stage_w, stage_h), Sense::hover());

            let painter = ui.painter();
            // 玄青暗房底框
            painter.rect_filled(
                stage_rect,
                CornerRadius::same(12),
                Color32::from_rgba_unmultiplied(8, 9, 18, 236),
            );
            painter.rect_stroke(
                stage_rect,
                CornerRadius::same(12),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(212, 208, 255, 44)),
                StrokeKind::Inside,
            );

            if let Some(project) = current_project {
                let aspect = (project.canvas_width.max(16) as f32)
                    / (project.canvas_height.max(16) as f32);
                let avail = stage_rect.shrink(14.0);
                let frame_size = if avail.width() / avail.height().max(1.0) > aspect {
                    vec2(avail.height() * aspect, avail.height())
                } else {
                    vec2(avail.width(), avail.width() / aspect)
                };
                let frame_rect = Rect::from_center_size(stage_rect.center(), frame_size);

                // 电影画幅纯黑幕布
                painter.rect_filled(frame_rect, CornerRadius::same(6), Color32::from_rgb(6, 7, 14));

                let (spans, _) = compute_v1_layout(&project.clips, project.canvas_fps);
                let active_clip = clip_at_playhead(project, state.playhead_ms);

                // 判断播放头是否落在某一段（idx >= 1）的入场转场重叠窗口内
                let active_transition = spans.iter().find(|s| {
                    s.clip_idx >= 1
                        && s.transition_overlap_ms > 0
                        && state.playhead_ms >= s.start_ms
                        && state.playhead_ms < s.start_ms.saturating_add(s.transition_overlap_ms)
                });

                let clipped = painter.with_clip_rect(frame_rect);

                if let Some(tr_span) = active_transition {
                    // 60fps 双纹理 GPU 实时转场混合
                    let prev_span = &spans[tr_span.clip_idx - 1];
                    let prev_clip = &project.clips[prev_span.clip_idx];
                    let cur_clip = &project.clips[tr_span.clip_idx];

                    let prev_progress = ((state.playhead_ms.saturating_sub(prev_span.start_ms) as f32)
                        / (prev_span.duration_ms.max(1) as f32))
                        .clamp(0.0, 1.0);
                    let cur_progress = ((state.playhead_ms.saturating_sub(tr_span.start_ms) as f32)
                        / (tr_span.duration_ms.max(1) as f32))
                        .clamp(0.0, 1.0);

                    let from_handle =
                        resolve_clip_texture_handle(ctx, prev_clip, state.playhead_ms, false);
                    let to_handle =
                        resolve_clip_texture_handle(ctx, cur_clip, state.playhead_ms, true);

                    let from_arg = from_handle
                        .as_ref()
                        .map(|h| (h.id(), clip_preview_uv(prev_clip, prev_progress)));
                    let to_arg = to_handle
                        .as_ref()
                        .map(|h| (h.id(), clip_preview_uv(cur_clip, cur_progress)));

                    let tr_p = ((state.playhead_ms.saturating_sub(tr_span.start_ms) as f32)
                        / (tr_span.transition_overlap_ms.max(1) as f32))
                        .clamp(0.0, 1.0);

                    crate::motion::paint_gpu_transition(
                        &clipped,
                        frame_rect,
                        from_arg,
                        to_arg,
                        &cur_clip.transition_kind,
                        tr_p,
                    );

                    // 右侧或左上提示当前正在 GPU 实时混合的转场类型
                    let tr_tag = Rect::from_min_size(
                        frame_rect.left_top() + vec2(8.0, 30.0),
                        vec2(104.0, 18.0),
                    );
                    clipped.rect_filled(
                        tr_tag,
                        CornerRadius::same(6),
                        Color32::from_rgba_unmultiplied(46, 30, 88, 212),
                    );
                    clipped.text(
                        tr_tag.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("转场 · {}", tr_span.transition_kind.label()),
                        FontId::proportional(9.5),
                        theme::LAVENDER,
                    );
                } else if let Some((clip_idx, clip, _)) = active_clip {
                    let span = spans.get(clip_idx);
                    let clip_progress = span.map_or(0.0, |s| {
                        ((state.playhead_ms.saturating_sub(s.start_ms) as f32)
                            / (s.duration_ms.max(1) as f32))
                            .clamp(0.0, 1.0)
                    });
                    let handle = resolve_clip_texture_handle(ctx, clip, state.playhead_ms, true);
                    if let Some(tex) = handle {
                        let uv = clip_preview_uv(clip, clip_progress);
                        clipped.image(tex.id(), frame_rect, uv, Color32::WHITE);
                    } else {
                        // 无纹理时呈现优雅胶片监视画面（显示预热进度提示）
                        clipped.rect_filled(
                            frame_rect,
                            CornerRadius::same(6),
                            Color32::from_rgba_unmultiplied(20, 24, 52, 240),
                        );
                        theme::sparkle(
                            &clipped,
                            frame_rect.center() - vec2(0.0, 18.0),
                            9.0,
                            theme::LAVENDER,
                        );
                        clipped.text(
                            frame_rect.center() + vec2(0.0, 8.0),
                            egui::Align2::CENTER_CENTER,
                            truncate_chars(&clip.name, 24),
                            FontId::proportional(theme::text::BODY),
                            theme::INK,
                        );
                        let loading_hint = ctx
                            .preview_engine
                            .filter(|e| e.stats().strip_loading)
                            .map(|_| "正在后台预热 GPU 预览帧环，请稍候…")
                            .unwrap_or("拖动下方时间标尺或点击播放即可实时合成预览");
                        clipped.text(
                            frame_rect.center() + vec2(0.0, 28.0),
                            egui::Align2::CENTER_CENTER,
                            format!("{} · {loading_hint}", clip_kind_label(&clip.kind)),
                            FontId::proportional(theme::text::MICRO),
                            theme::FAINT,
                        );
                    }
                } else {
                    clipped.text(
                        frame_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "时间线暂无片段 · 从左栏上传视频或将图库作品加入主轨",
                        FontId::proportional(theme::text::CAPTION),
                        theme::FAINT,
                    );
                }

                // 实时叠加当前片段的滤镜氛围纱与暗角
                if let Some((_, clip, _)) = active_clip {
                    let preset = VideoFilterPreset::from_slug(&clip.preset);
                    let veil = match preset {
                        VideoFilterPreset::None => None,
                        VideoFilterPreset::Moonlight => {
                            Some(Color32::from_rgba_unmultiplied(120, 146, 255, 34))
                        }
                        VideoFilterPreset::Cinematic => {
                            Some(Color32::from_rgba_unmultiplied(40, 118, 134, 32))
                        }
                        VideoFilterPreset::Vintage => {
                            Some(Color32::from_rgba_unmultiplied(196, 138, 72, 36))
                        }
                        VideoFilterPreset::Cyber => {
                            Some(Color32::from_rgba_unmultiplied(168, 74, 246, 36))
                        }
                        VideoFilterPreset::Bw => {
                            Some(Color32::from_rgba_unmultiplied(195, 200, 212, 34))
                        }
                    };
                    if let Some(col) = veil {
                        clipped.rect_filled(frame_rect, CornerRadius::ZERO, col);
                    }
                    if clip.vignette > 0.05 {
                        let v_alpha = (clip.vignette.clamp(0.0, 1.0) * 140.0) as u8;
                        let border_w = (frame_rect.width().min(frame_rect.height()) * 0.14).max(8.0);
                        clipped.rect_stroke(
                            frame_rect,
                            CornerRadius::ZERO,
                            Stroke::new(border_w, Color32::from_rgba_unmultiplied(4, 5, 12, v_alpha)),
                            StrokeKind::Inside,
                        );
                    }
                    if preset != VideoFilterPreset::None {
                        let tag = Rect::from_min_size(
                            frame_rect.left_top() + vec2(8.0, 8.0),
                            vec2(66.0, 18.0),
                        );
                        clipped.rect_filled(
                            tag,
                            CornerRadius::same(6),
                            Color32::from_rgba_unmultiplied(16, 18, 42, 205),
                        );
                        clipped.text(
                            tag.center(),
                            egui::Align2::CENTER_CENTER,
                            preset.label(),
                            FontId::proportional(9.5),
                            theme::LAVENDER,
                        );
                    }
                }

                // 实时叠加当前播放头命中的所有 T1 字幕花字
                let scale_factor =
                    (frame_rect.height() / (project.canvas_height.max(1) as f32)).clamp(0.15, 2.0);
                for ov in &project.overlays {
                    if state.playhead_ms >= ov.start_ms && state.playhead_ms <= ov.end_ms {
                        paint_overlay_preview(&clipped, frame_rect, ov, scale_factor);
                    }
                }

                // 画幅细边与时间码浮标
                painter.rect_stroke(
                    frame_rect,
                    CornerRadius::same(6),
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(230, 226, 255, 58)),
                    StrokeKind::Inside,
                );
                let tc_badge = Rect::from_min_size(
                    pos2(frame_rect.right() - 78.0, frame_rect.top() + 8.0),
                    vec2(70.0, 19.0),
                );
                painter.rect_filled(
                    tc_badge,
                    CornerRadius::same(6),
                    Color32::from_rgba_unmultiplied(12, 14, 30, 210),
                );
                painter.text(
                    tc_badge.center(),
                    egui::Align2::CENTER_CENTER,
                    format_timecode(state.playhead_ms),
                    FontId::monospace(10.0),
                    theme::INK,
                );

                // 监视器左下角：极简玻璃 GPU 性能与帧环缓存状态徽章
                let perf_text = build_monitor_perf_badge_text(ctx, !project.clips.is_empty());
                if !perf_text.is_empty() {
                    let perf_galley = painter.layout_no_wrap(
                        perf_text,
                        FontId::proportional(9.5),
                        if ctx.hw_accelerated { theme::OK } else { theme::DIM },
                    );
                    let badge_w = (perf_galley.size().x + 14.0).min(frame_rect.width() - 16.0);
                    let perf_rect = Rect::from_min_size(
                        pos2(frame_rect.left() + 8.0, frame_rect.bottom() - 26.0),
                        vec2(badge_w.max(40.0), 19.0),
                    );
                    painter.rect_filled(
                        perf_rect,
                        CornerRadius::same(6),
                        Color32::from_rgba_unmultiplied(11, 13, 28, 208),
                    );
                    painter.rect_stroke(
                        perf_rect,
                        CornerRadius::same(6),
                        Stroke::new(
                            1.0,
                            if ctx.hw_accelerated {
                                Color32::from_rgba_unmultiplied(110, 224, 190, 96)
                            } else {
                                Color32::from_rgba_unmultiplied(208, 210, 255, 48)
                            },
                        ),
                        StrokeKind::Inside,
                    );
                    painter.with_clip_rect(perf_rect.shrink(3.0)).galley(
                        pos2(
                            perf_rect.left() + 7.0,
                            perf_rect.center().y - perf_galley.size().y * 0.5,
                        ),
                        perf_galley,
                        if ctx.hw_accelerated { theme::OK } else { theme::DIM },
                    );
                }
            } else {
                painter.text(
                    stage_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "请先在左栏创建一个视频工程",
                    FontId::proportional(theme::text::BODY),
                    theme::FAINT,
                );
            }

            ui.add_space(6.0);

            // 下方播放走带与画幅控制栏（紧凑单行，确保时间码与画幅快选零重叠）
            let total_ms = current_project.map_or(0, project_total_duration_ms);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                let has_proj = current_project.is_some();

                if theme::pill_button(ui, "|<", false, vec2(32.0, 25.0))
                    .on_hover_text("回到首帧")
                    .clicked()
                    && has_proj
                {
                    state.playhead_ms = 0;
                    state.playhead_frac_ms = 0.0;
                    state.playing = false;
                    if let Some(p) = current_project {
                        maybe_request_scrub_frame(ctx, p, 0, actions);
                    }
                }
                if theme::pill_button(ui, "-0.5s", false, vec2(46.0, 25.0))
                    .on_hover_text("后退 0.5 秒")
                    .clicked()
                    && has_proj
                {
                    state.playhead_ms = state.playhead_ms.saturating_sub(500);
                    state.playhead_frac_ms = state.playhead_ms as f64;
                    if let Some(p) = current_project {
                        maybe_request_scrub_frame(ctx, p, state.playhead_ms, actions);
                    }
                }

                let play_lbl = if state.playing { "⏸ 暂停" } else { "▶ 播放" };
                if theme::pill_button(ui, play_lbl, state.playing, vec2(60.0, 25.0)).clicked()
                    && has_proj
                    && total_ms > 0
                {
                    state.playing = !state.playing;
                    if state.playing && state.playhead_ms >= total_ms {
                        state.playhead_ms = 0;
                        state.playhead_frac_ms = 0.0;
                    }
                }

                if theme::pill_button(ui, "+0.5s", false, vec2(46.0, 25.0))
                    .on_hover_text("前进 0.5 秒")
                    .clicked()
                    && has_proj
                {
                    state.playhead_ms = state.playhead_ms.saturating_add(500).min(total_ms);
                    state.playhead_frac_ms = state.playhead_ms as f64;
                    if let Some(p) = current_project {
                        maybe_request_scrub_frame(ctx, p, state.playhead_ms, actions);
                    }
                }

                // 切刀分割按钮（按播放头在当前命中片段处切开；atMs 为相对 clip.in_ms 的偏移）
                let can_split = current_project.is_some_and(|p| {
                    clip_at_playhead(p, state.playhead_ms).is_some_and(|(_, clip, src_at)| {
                        src_at > clip.in_ms + 120 && src_at + 120 < clip.out_ms
                    })
                });
                if ui
                    .add_enabled(
                        can_split,
                        egui::Button::new(
                            RichText::new("分割")
                                .size(11.0)
                                .color(if can_split { theme::WARN } else { theme::FAINT }),
                        ),
                    )
                    .on_hover_text("在当前播放头位置将 V1 片段分割为两段")
                    .clicked()
                {
                    if let Some(p) = current_project {
                        if let Some((_, clip, src_at)) = clip_at_playhead(p, state.playhead_ms) {
                            actions.push(VideoStudioAction::ApplyEdit {
                                project_id: p.id.clone(),
                                edit_json: build_edit_split(
                                    &clip.id,
                                    src_at.saturating_sub(clip.in_ms),
                                ),
                            });
                            state.notice =
                                format!("已在 {} 处切分片段", format_timecode(state.playhead_ms));
                        }
                    }
                }

                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        format_timecode(state.playhead_ms),
                        format_timecode(total_ms)
                    ))
                    .size(10.5)
                    .monospace()
                    .color(theme::DIM),
                );

                // 画幅规格快选
                if let Some(p) = current_project {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for (lbl, tip, w, h) in [
                            ("1:1", "1:1 方形画幅 (1024×1024)", 1024u32, 1024u32),
                            ("9:16", "9:16 竖屏画幅 (720×1280)", 720, 1280),
                            ("16:9", "16:9 横屏画幅 (1280×720)", 1280, 720),
                        ] {
                            let is_cur = p.canvas_width == w && p.canvas_height == h;
                            if theme::pill_button(ui, lbl, is_cur, vec2(44.0, 24.0))
                                .on_hover_text(tip)
                                .clicked()
                                && !is_cur
                            {
                                actions.push(VideoStudioAction::ApplyEdit {
                                    project_id: p.id.clone(),
                                    edit_json: build_edit_set_canvas_spec(w, h, p.canvas_fps),
                                });
                                state.notice = format!("已切换工程画幅为 {lbl} ({w}×{h})");
                            }
                        }
                    });
                }
            });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn build_monitor_perf_badge_text(ctx: &VideoStudioContext<'_>, has_clips: bool) -> String {
    let hw_prefix = match ctx.hw_display_name {
        Some(name) if ctx.hw_accelerated => format!("⚡ {name} · "),
        Some(name) => format!("{name} · "),
        None => String::new(),
    };
    if let Some(engine) = ctx.preview_engine {
        let st = engine.stats();
        let total_cached = st.cached_video_frames + st.cached_image_clips;
        if !has_clips {
            return format!("{hw_prefix}GPU 实时合成就绪");
        }
        if st.strip_loading && total_cached == 0 {
            return format!("{hw_prefix}预热预览帧中…");
        }
        if st.strip_loading {
            return format!("{hw_prefix}预热预览帧中 (已缓存 {total_cached} 帧)");
        }
        return format!("{hw_prefix}GPU 实时合成 (已缓存 {total_cached} 帧)");
    }
    if hw_prefix.is_empty() {
        String::new()
    } else {
        format!("{hw_prefix}GPU 实时合成")
    }
}

fn paint_overlay_preview(
    painter: &egui::Painter,
    frame_rect: Rect,
    ov: &OverlayView,
    scale_factor: f32,
) {
    let center = pos2(
        frame_rect.left() + frame_rect.width() * ov.x_ratio.clamp(0.05, 0.95),
        frame_rect.top() + frame_rect.height() * ov.y_ratio.clamp(0.05, 0.95),
    );
    let px = ((ov.font_size as f32) * scale_factor).clamp(10.0, 42.0);
    let color = parse_hex_color(&ov.color).unwrap_or(theme::INK);
    let galley = painter.layout_no_wrap(ov.text.clone(), FontId::proportional(px), color);
    let text_rect = Rect::from_center_size(center, galley.size());

    match ov.style.as_str() {
        "title" => {
            // 居中柔和光晕大标题
            painter.text(
                center + vec2(0.0, 1.5),
                egui::Align2::CENTER_CENTER,
                &ov.text,
                FontId::proportional(px),
                Color32::from_rgba_unmultiplied(12, 10, 34, 195),
            );
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                &ov.text,
                FontId::proportional(px),
                color,
            );
        }
        "badge" => {
            let pill = text_rect.expand2(vec2(12.0, 5.0));
            painter.rect_filled(
                pill,
                CornerRadius::same(12),
                Color32::from_rgba_unmultiplied(104, 126, 238, 210),
            );
            painter.rect_stroke(
                pill,
                CornerRadius::same(12),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(240, 238, 255, 160)),
                StrokeKind::Inside,
            );
            painter.galley(text_rect.min, galley, color);
        }
        "kinetic" => {
            // 双层星芒错位动感花字
            painter.text(
                center + vec2(2.0, 2.0),
                egui::Align2::CENTER_CENTER,
                &ov.text,
                FontId::proportional(px),
                Color32::from_rgba_unmultiplied(166, 134, 255, 190),
            );
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                &ov.text,
                FontId::proportional(px),
                color,
            );
            theme::sparkle(
                painter,
                pos2(text_rect.right() + 8.0, text_rect.top()),
                4.5,
                theme::LAVENDER,
            );
        }
        _ => {
            // subtitle 默认深靛圆角字幕底条
            let bg = text_rect.expand2(vec2(10.0, 4.0));
            painter.rect_filled(
                bg,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(12, 14, 34, 198),
            );
            painter.galley(text_rect.min, galley, color);
        }
    }
}

/// 右上（308px）：一键导演风格包 + 调色特效 / 转场变速 / 花字字幕 检视器。
fn draw_timeline_inspector(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    height: f32,
    actions: &mut Vec<VideoStudioAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_height((height - 20.0).max(240.0));

            // 顶部紧凑一行：一键导演风格包胶囊
            let fallback_presets;
            let presets: &[DirectorPresetView] = if ctx.director_presets.is_empty() {
                fallback_presets = fallback_director_presets();
                &fallback_presets
            } else {
                ctx.director_presets
            };
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("导演风格包")
                        .size(10.0)
                        .strong()
                        .color(theme::LAVENDER),
                );
                ui.label(
                    RichText::new("一键套用全片")
                        .size(9.5)
                        .color(theme::FAINT),
                );
            });
            ui.add_space(3.0);
            let has_clips = current_project.is_some_and(|p| !p.clips.is_empty());
            egui::ScrollArea::horizontal()
                .id_salt("video_director_presets_strip")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        for preset in presets {
                            let accent = parse_hex_color(&preset.accent_color)
                                .unwrap_or(theme::LAVENDER);
                            let (r, resp) = ui.allocate_exact_size(
                                vec2(68.0, 22.0),
                                if has_clips { Sense::click() } else { Sense::hover() },
                            );
                            let painter = ui.painter();
                            let fill = if !has_clips {
                                Color32::from_rgba_unmultiplied(28, 30, 56, 130)
                            } else if resp.hovered() {
                                Color32::from_rgba_unmultiplied(
                                    accent.r(),
                                    accent.g(),
                                    accent.b(),
                                    72,
                                )
                            } else {
                                Color32::from_rgba_unmultiplied(26, 28, 56, 200)
                            };
                            painter.rect_filled(r, CornerRadius::same(11), fill);
                            painter.rect_stroke(
                                r,
                                CornerRadius::same(11),
                                Stroke::new(
                                    1.0,
                                    if resp.hovered() && has_clips {
                                        accent
                                    } else {
                                        Color32::from_rgba_unmultiplied(
                                            accent.r(),
                                            accent.g(),
                                            accent.b(),
                                            110,
                                        )
                                    },
                                ),
                                StrokeKind::Inside,
                            );
                            painter.circle_filled(
                                pos2(r.left() + 9.0, r.center().y),
                                3.0,
                                if has_clips { accent } else { theme::FAINT },
                            );
                            painter.text(
                                pos2(r.left() + 16.0, r.center().y),
                                egui::Align2::LEFT_CENTER,
                                truncate_chars(&preset.name, 4),
                                FontId::proportional(10.0),
                                if has_clips { theme::INK } else { theme::FAINT },
                            );
                            if has_clips && resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let tip = if preset.tagline.is_empty() {
                                preset.description.clone()
                            } else if preset.description.is_empty() {
                                preset.tagline.clone()
                            } else {
                                format!("{}\n{}", preset.tagline, preset.description)
                            };
                            if resp.on_hover_text(tip).clicked() && has_clips {
                                if let Some(proj) = current_project {
                                    apply_director_preset(proj, preset, state, actions);
                                }
                            }
                        }
                    });
                });

            ui.add_space(6.0);

            // 3 枚检视器页签胶囊
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let tab_w = ((ui.available_width() - 8.0) / 3.0).max(70.0);
                for tab in TimelineInspectorTab::ALL {
                    if theme::pill_button(
                        ui,
                        tab.label(),
                        state.inspector_tab == tab,
                        vec2(tab_w, 26.0),
                    )
                    .clicked()
                    {
                        state.inspector_tab = tab;
                    }
                }
            });

            ui.add_space(8.0);
            let scroll_h = (height - 104.0).max(132.0);
            egui::ScrollArea::vertical()
                .id_salt("video_inspector_scroll")
                .max_height(scroll_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let Some(project) = current_project else {
                        ui.label(
                            RichText::new("请先选择或创建一个工程")
                                .size(theme::text::CAPTION)
                                .color(theme::FAINT),
                        );
                        return;
                    };

                    let selected_clip = state
                        .selected_clip_id
                        .as_deref()
                        .and_then(|cid| {
                            project
                                .clips
                                .iter()
                                .enumerate()
                                .find(|(_, c)| c.id == cid)
                        });

                    match state.inspector_tab {
                        TimelineInspectorTab::Effects => {
                            draw_inspector_effects(ui, state, project, selected_clip, actions);
                        }
                        TimelineInspectorTab::Motion => {
                            draw_inspector_motion(ui, state, project, selected_clip, actions);
                        }
                        TimelineInspectorTab::Overlays => {
                            draw_inspector_overlays(ui, state, project, actions);
                        }
                    }
                });
        });
    theme::refract_after(ui, inner.response.rect);
}

fn apply_director_preset(
    project: &VideoProjectView,
    preset: &DirectorPresetView,
    state: &mut VideoStudioState,
    actions: &mut Vec<VideoStudioAction>,
) {
    for (idx, clip) in project.clips.iter().enumerate() {
        actions.push(VideoStudioAction::ApplyEdit {
            project_id: project.id.clone(),
            edit_json: build_edit_set_effects(&clip.id, &preset.effects),
        });
        if idx >= 1 {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_transition(
                    &clip.id,
                    preset.transition.kind,
                    preset.transition.duration_ms,
                ),
            });
        }
        if clip.kind == "image" {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_ken_burns(&clip.id, preset.ken_burns),
            });
        }
    }
    state.edit_effect = preset.effects.clamped();
    state.edit_transition_kind = preset.transition.kind;
    state.edit_transition_ms = preset.transition.duration_ms.clamp(100, 3000);
    state.edit_ken_burns = preset.ken_burns;
    state.overlay_style = preset.text_style.style.clone();
    state.overlay_color = preset.text_style.color.clone();
    state.overlay_font_size = preset.text_style.font_size.clamp(18, 96);
    state.overlay_y = preset.text_style.y_ratio.clamp(0.08, 0.94);
    state.notice = format!(
        "已一键套用导演风格包「{}」（共 {} 段）",
        preset.name,
        project.clips.len()
    );
}

fn draw_inspector_effects(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    project: &VideoProjectView,
    selected_clip: Option<(usize, &VideoClipView)>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let Some((_, clip)) = selected_clip else {
        ui.label(
            RichText::new("在下方时间线点击任意 V1 片段即可调整滤镜与色彩。")
                .size(theme::text::CAPTION)
                .color(theme::FAINT),
        );
        return;
    };

    ui.label(
        RichText::new(format!("当前片段：{}", truncate_chars(&clip.name, 20)))
            .size(11.0)
            .strong()
            .color(theme::INK),
    );
    ui.add_space(6.0);

    ui.label(RichText::new("滤镜调色预设").size(10.5).color(theme::ACCENT));
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for preset in VideoFilterPreset::ALL {
            if theme::pill_button(
                ui,
                preset.label(),
                state.edit_effect.preset == preset,
                vec2(82.0, 24.0),
            )
            .clicked()
            {
                state.edit_effect.preset = preset;
            }
        }
    });

    ui.add_space(8.0);
    ui.label(RichText::new("精细调色参数").size(10.5).color(theme::ACCENT));
    ui.add_space(4.0);

    ui.add(
        egui::Slider::new(&mut state.edit_effect.brightness, -1.0..=1.0)
            .text("亮度")
            .fixed_decimals(2),
    );
    ui.add(
        egui::Slider::new(&mut state.edit_effect.contrast, 0.2..=2.5)
            .text("对比度")
            .fixed_decimals(2),
    );
    ui.add(
        egui::Slider::new(&mut state.edit_effect.saturation, 0.0..=3.0)
            .text("饱和度")
            .fixed_decimals(2),
    );
    ui.add(
        egui::Slider::new(&mut state.edit_effect.blur, 0.0..=12.0)
            .text("高斯模糊")
            .fixed_decimals(1),
    );
    ui.add(
        egui::Slider::new(&mut state.edit_effect.vignette, 0.0..=1.0)
            .text("电影暗角")
            .fixed_decimals(2),
    );
    ui.add(
        egui::Slider::new(&mut state.edit_effect.sharpen, 0.0..=2.0)
            .text("锐化")
            .fixed_decimals(2),
    );

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if theme::pill_button(ui, "水平翻转", state.edit_effect.flip_h, vec2(86.0, 24.0)).clicked()
        {
            state.edit_effect.flip_h = !state.edit_effect.flip_h;
        }
        if theme::pill_button(ui, "垂直翻转", state.edit_effect.flip_v, vec2(86.0, 24.0)).clicked()
        {
            state.edit_effect.flip_v = !state.edit_effect.flip_v;
        }
        if theme::pill_button(ui, "重置原色", false, vec2(74.0, 24.0)).clicked() {
            state.edit_effect = VideoEffect::default();
        }
    });

    ui.add_space(8.0);
    if theme::primary_button(ui, "应用调色与特效", true, vec2(ui.available_width(), 30.0)).clicked()
    {
        actions.push(VideoStudioAction::ApplyEdit {
            project_id: project.id.clone(),
            edit_json: build_edit_set_effects(&clip.id, &state.edit_effect),
        });
        state.notice = format!("已更新「{}」的调色特效", truncate_chars(&clip.name, 14));
    }
}

fn draw_inspector_motion(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    project: &VideoProjectView,
    selected_clip: Option<(usize, &VideoClipView)>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let Some((clip_idx, clip)) = selected_clip else {
        ui.label(
            RichText::new("在下方时间线点击任意 V1 片段即可配置转场、变速与运镜。")
                .size(theme::text::CAPTION)
                .color(theme::FAINT),
        );
        return;
    };

    ui.label(
        RichText::new(format!("片段 #{} · {}", clip_idx + 1, truncate_chars(&clip.name, 16)))
            .size(11.0)
            .strong()
            .color(theme::INK),
    );
    ui.add_space(6.0);

    // 1. xfade 入场转场（作用于第 2 段及以后片段与前一段的衔接）
    ui.label(RichText::new("入场转场（xfade）").size(10.5).color(theme::ACCENT));
    ui.add_space(4.0);
    if clip_idx == 0 {
        theme::glass_sunken()
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.label(
                    RichText::new("首段为片头，请选中第 2 段及以后片段设置入场转场")
                        .size(10.5)
                        .color(theme::DIM),
                );
                if let Some(second) = project.clips.get(1) {
                    ui.add_space(4.0);
                    if theme::pill_button(ui, "选中第 2 段设置转场", false, vec2(138.0, 22.0))
                        .clicked()
                    {
                        state.selected_clip_id = Some(second.id.clone());
                        sync_inspector_from_clip(state, second);
                    }
                }
            });
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for kind in VideoTransitionKind::ALL {
                if theme::pill_button(
                    ui,
                    kind.label(),
                    state.edit_transition_kind == kind,
                    vec2(64.0, 24.0),
                )
                .clicked()
                {
                    state.edit_transition_kind = kind;
                }
            }
        });
        ui.add_space(4.0);
        let mut tr_ms = state.edit_transition_ms as u32;
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut tr_ms, 150..=2000).text("时长").suffix("ms"));
            state.edit_transition_ms = tr_ms as u64;
        });
        if theme::pill_button(ui, "应用入场转场", true, vec2(ui.available_width(), 26.0)).clicked() {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_transition(
                    &clip.id,
                    state.edit_transition_kind,
                    state.edit_transition_ms,
                ),
            });
            state.notice = format!(
                "已设置片段 #{} 入场转场：{}（{}ms）",
                clip_idx + 1,
                state.edit_transition_kind.label(),
                state.edit_transition_ms
            );
        }
    }

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    // 2. 变速与音量
    ui.label(RichText::new("变速与音量").size(10.5).color(theme::ACCENT));
    ui.add(
        egui::Slider::new(&mut state.edit_speed, 0.25..=4.0)
            .text("倍速")
            .suffix("x")
            .fixed_decimals(2),
    );
    let mut vol_pct = (state.edit_volume * 100.0).round() as u32;
    if ui
        .add(egui::Slider::new(&mut vol_pct, 0..=200).text("音量").suffix("%"))
        .changed()
    {
        state.edit_volume = (vol_pct as f32) / 100.0;
    }
    ui.horizontal(|ui| {
        let half = ((ui.available_width() - 6.0) * 0.5).max(80.0);
        if theme::pill_button(ui, "应用倍速", false, vec2(half, 24.0)).clicked() {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_speed(&clip.id, state.edit_speed),
            });
            state.notice = format!("已调整片段速度为 {:.2}x", state.edit_speed);
        }
        if theme::pill_button(ui, "应用音量", false, vec2(half, 24.0)).clicked() {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_volume(&clip.id, state.edit_volume),
            });
            state.notice = format!("已调整片段音量为 {vol_pct}%");
        }
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    // 3. 静态图 Ken Burns 运镜与时长
    ui.label(
        RichText::new("图片运镜（Ken Burns）与时长")
            .size(10.5)
            .color(theme::LAVENDER),
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for kb in KenBurnsMotion::ALL {
            if theme::pill_button(
                ui,
                kb.label(),
                state.edit_ken_burns == kb,
                vec2(50.0, 23.0),
            )
            .clicked()
            {
                state.edit_ken_burns = kb;
                actions.push(VideoStudioAction::ApplyEdit {
                    project_id: project.id.clone(),
                    edit_json: build_edit_set_ken_burns(&clip.id, kb),
                });
                state.notice = format!("已应用运镜：{}", kb.label());
            }
        }
    });
    ui.add_space(4.0);
    let mut dur_s = (state.edit_still_duration_ms as f32) / 1000.0;
    ui.horizontal(|ui| {
        ui.label(RichText::new("停留时长").size(10.5).color(theme::FAINT));
        if ui
            .add(
                egui::DragValue::new(&mut dur_s)
                    .speed(0.1)
                    .range(0.5..=30.0)
                    .suffix("s")
                    .max_decimals(1),
            )
            .changed()
        {
            state.edit_still_duration_ms = (dur_s * 1000.0).round() as u64;
        }
        if theme::pill_button(ui, "更新时长", false, vec2(68.0, 22.0)).clicked() {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_set_clip_duration(&clip.id, state.edit_still_duration_ms),
            });
            state.notice = format!("已更新片段时长为 {:.1}s", dur_s);
        }
    });

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    // 4. 入出点裁剪与排序删除
    ui.label(RichText::new("入出点裁剪与排序").size(10.5).color(theme::ACCENT));
    let max_src = clip.source_duration_ms.max(500);
    ui.horizontal(|ui| {
        ui.label(RichText::new("入点").size(10.0).color(theme::FAINT));
        ui.add(
            egui::DragValue::new(&mut state.edit_in_ms)
                .speed(50.0)
                .range(0..=max_src.saturating_sub(200))
                .suffix("ms"),
        );
        ui.label(RichText::new("出点").size(10.0).color(theme::FAINT));
        ui.add(
            egui::DragValue::new(&mut state.edit_out_ms)
                .speed(50.0)
                .range((state.edit_in_ms + 200)..=max_src)
                .suffix("ms"),
        );
    });
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        if theme::pill_button(ui, "应用裁剪", false, vec2(66.0, 24.0)).clicked() {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_trim(&clip.id, state.edit_in_ms, state.edit_out_ms),
            });
            state.notice = "已更新片段入出点".to_owned();
        }
        if ui
            .add_enabled(clip_idx > 0, egui::Button::new(RichText::new("左移").size(10.5)))
            .clicked()
        {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_reorder(&clip.id, clip_idx - 1),
            });
        }
        if ui
            .add_enabled(
                clip_idx + 1 < project.clips.len(),
                egui::Button::new(RichText::new("右移").size(10.5)),
            )
            .clicked()
        {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_reorder(&clip.id, clip_idx + 1),
            });
        }
        if ui
            .button(RichText::new("删除片段").size(10.5).color(theme::ERR))
            .clicked()
        {
            actions.push(VideoStudioAction::ApplyEdit {
                project_id: project.id.clone(),
                edit_json: build_edit_delete(&clip.id),
            });
            state.selected_clip_id = None;
            state.notice = "已删除选中视频片段".to_owned();
        }
    });
}

fn draw_inspector_overlays(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    project: &VideoProjectView,
    actions: &mut Vec<VideoStudioAction>,
) {
    ui.label(
        RichText::new(format!("已有花字字幕（{}）", project.overlays.len()))
            .size(10.5)
            .strong()
            .color(theme::ACCENT),
    );
    ui.add_space(4.0);
    if project.overlays.is_empty() {
        ui.label(
            RichText::new("暂无花字，在下方新建一条后将实时显示在监视器与 T1 字幕轨。")
                .size(10.5)
                .color(theme::FAINT),
        );
    } else {
        for ov in &project.overlays {
            let selected = state.selected_overlay_id.as_deref() == Some(ov.id.as_str());
            theme::glass_sunken()
                .inner_margin(Margin::symmetric(8, 5))
                .stroke(Stroke::new(
                    1.0,
                    if selected { theme::WARN } else { theme::EDGE },
                ))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(truncate_chars(&ov.text, 14))
                                        .size(11.0)
                                        .color(theme::INK),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            state.selected_overlay_id = Some(ov.id.clone());
                            state.playhead_ms = ov.start_ms;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("删除").size(10.0).color(theme::ERR),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                actions.push(VideoStudioAction::ApplyEdit {
                                    project_id: project.id.clone(),
                                    edit_json: build_edit_remove_overlay(&ov.id),
                                });
                            }
                            ui.label(
                                RichText::new(format!(
                                    "{}-{}",
                                    format_timecode(ov.start_ms),
                                    format_timecode(ov.end_ms)
                                ))
                                .size(9.5)
                                .monospace()
                                .color(theme::FAINT),
                            );
                        });
                    });
                });
            ui.add_space(3.0);
        }
    }

    ui.add_space(8.0);
    ui.separator();
    ui.add_space(6.0);

    // 新增字幕花字表单
    ui.label(RichText::new("添加新花字 / 字幕").size(10.5).strong().color(theme::LAVENDER));
    ui.add_space(4.0);
    theme::glass_sunken()
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.overlay_text)
                    .hint_text("输入字幕或片头标题文字")
                    .background_color(Color32::TRANSPARENT)
                    .text_color(theme::INK)
                    .frame(false)
                    .desired_width(f32::INFINITY),
            );
        });
    ui.add_space(5.0);

    ui.horizontal(|ui| {
        ui.label(RichText::new("起").size(10.0).color(theme::FAINT));
        ui.add(
            egui::DragValue::new(&mut state.overlay_start_ms)
                .speed(100.0)
                .suffix("ms"),
        );
        ui.label(RichText::new("止").size(10.0).color(theme::FAINT));
        ui.add(
            egui::DragValue::new(&mut state.overlay_end_ms)
                .speed(100.0)
                .range((state.overlay_start_ms + 200)..=600_000)
                .suffix("ms"),
        );
        if ui
            .small_button("取播放头")
            .on_hover_text("将起点设为当前播放头，时长 3 秒")
            .clicked()
        {
            state.overlay_start_ms = state.playhead_ms;
            state.overlay_end_ms = state.playhead_ms.saturating_add(3000);
        }
    });

    ui.add(
        egui::Slider::new(&mut state.overlay_x, 0.05..=0.95)
            .text("水平 X")
            .fixed_decimals(2),
    );
    ui.add(
        egui::Slider::new(&mut state.overlay_y, 0.08..=0.94)
            .text("垂直 Y")
            .fixed_decimals(2),
    );
    ui.add(egui::Slider::new(&mut state.overlay_font_size, 18..=96).text("字号"));

    ui.add_space(4.0);
    ui.label(RichText::new("样式风格").size(10.0).color(theme::FAINT));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for (slug, lbl) in [
            ("title", "标题"),
            ("subtitle", "字幕"),
            ("badge", "徽章"),
            ("kinetic", "动感"),
        ] {
            if theme::pill_button(ui, lbl, state.overlay_style == slug, vec2(58.0, 23.0)).clicked()
            {
                state.overlay_style = slug.to_owned();
            }
        }
    });

    ui.add_space(4.0);
    ui.label(RichText::new("文字颜色").size(10.0).color(theme::FAINT));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
        for (hex, rgb) in [
            ("#F4F2FF", Color32::from_rgb(244, 242, 255)),
            ("#8EA6FF", Color32::from_rgb(142, 166, 255)),
            ("#B9A4F5", Color32::from_rgb(185, 164, 245)),
            ("#6EE0BE", Color32::from_rgb(110, 224, 190)),
            ("#F0C878", Color32::from_rgb(240, 200, 120)),
            ("#FF90AC", Color32::from_rgb(255, 144, 172)),
        ] {
            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
            ui.painter().rect_filled(r, CornerRadius::same(5), rgb);
            let active = state.overlay_color.eq_ignore_ascii_case(hex);
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(5),
                Stroke::new(if active { 2.0 } else { 1.0 }, if active { Color32::WHITE } else { theme::EDGE }),
                StrokeKind::Inside,
            );
            if resp.clicked() {
                state.overlay_color = hex.to_owned();
            }
        }
    });

    ui.add_space(8.0);
    let can_add = !state.overlay_text.trim().is_empty();
    if theme::primary_button(ui, "+ 添加花字到 T1 轨", can_add, vec2(ui.available_width(), 28.0))
        .clicked()
    {
        let overlay = VideoTextOverlay {
            id: format!("ov-{}", short_id()),
            text: state.overlay_text.trim().to_owned(),
            start_ms: state.overlay_start_ms,
            end_ms: state.overlay_end_ms.max(state.overlay_start_ms + 300),
            x_ratio: state.overlay_x,
            y_ratio: state.overlay_y,
            font_size: state.overlay_font_size,
            color: state.overlay_color.clone(),
            bg_color: None,
            style: state.overlay_style.clone(),
        };
        actions.push(VideoStudioAction::ApplyEdit {
            project_id: project.id.clone(),
            edit_json: build_edit_add_overlay(&overlay),
        });
        state.notice = "已添加花字字幕到 T1 轨道".to_owned();
    }
}

/// 底部全宽（204px）：工业多轨 NLE 时间线（标尺 + V1 / T1 / A1 + 可拖拽发光红紫播放头）。
fn draw_nle_multitrack(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    height: f32,
    actions: &mut Vec<VideoStudioAction>,
) {
    let inner = theme::glass_card()
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            let avail_w = ui.available_width();
            let canvas_h = (height - 22.0).max(168.0);
            let (full_rect, _) = ui.allocate_exact_size(vec2(avail_w, canvas_h), Sense::hover());

            let header_w = 78.0_f32;
            let ruler_h = 26.0_f32;
            let v1_h = 54.0_f32;
            let t1_h = 34.0_f32;
            let a1_h = (canvas_h - ruler_h - v1_h - t1_h - 12.0).max(36.0);

            let track_left = full_rect.left() + header_w;
            let track_w = (full_rect.width() - header_w).max(120.0);

            let ruler_rect =
                Rect::from_min_size(pos2(track_left, full_rect.top()), vec2(track_w, ruler_h));
            let v1_rect = Rect::from_min_size(
                pos2(track_left, ruler_rect.bottom() + 4.0),
                vec2(track_w, v1_h),
            );
            let t1_rect = Rect::from_min_size(
                pos2(track_left, v1_rect.bottom() + 4.0),
                vec2(track_w, t1_h),
            );
            let a1_rect = Rect::from_min_size(
                pos2(track_left, t1_rect.bottom() + 4.0),
                vec2(track_w, a1_h),
            );

            let painter = ui.painter().clone();
            painter.rect_filled(full_rect, CornerRadius::same(10), Color32::from_rgba_unmultiplied(12, 13, 28, 224));
            painter.rect_filled(
                Rect::from_min_size(full_rect.min, vec2(header_w - 2.0, canvas_h)),
                CornerRadius { nw: 10, sw: 10, ne: 0, se: 0 },
                Color32::from_rgba_unmultiplied(20, 22, 48, 236),
            );
            painter.rect_filled(ruler_rect, CornerRadius { nw: 0, ne: 10, sw: 0, se: 0 }, Color32::from_rgba_unmultiplied(16, 18, 40, 240));
            for lane in [v1_rect, t1_rect, a1_rect] {
                painter.rect_filled(lane, CornerRadius::same(6), Color32::from_rgba_unmultiplied(16, 18, 36, 195));
                painter.rect_stroke(
                    lane,
                    CornerRadius::same(6),
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(210, 212, 255, 24)),
                    StrokeKind::Inside,
                );
            }

            // 左侧轨道头标签与色条
            painter.text(
                pos2(full_rect.left() + 10.0, ruler_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "时间标尺",
                FontId::proportional(10.0),
                theme::FAINT,
            );
            for (lane, name, accent) in [
                (v1_rect, "V1 主轨", theme::ACCENT),
                (t1_rect, "T1 花字", theme::WARN),
                (a1_rect, "A1 音轨", theme::OK),
            ] {
                let hdr = Rect::from_min_size(
                    pos2(full_rect.left() + 4.0, lane.top()),
                    vec2(header_w - 10.0, lane.height()),
                );
                painter.rect_filled(
                    Rect::from_min_size(hdr.min + vec2(0.0, 6.0), vec2(3.0, (hdr.height() - 12.0).max(8.0))),
                    CornerRadius::same(2),
                    accent,
                );
                painter.text(
                    pos2(hdr.left() + 10.0, hdr.center().y),
                    egui::Align2::LEFT_CENTER,
                    name,
                    FontId::proportional(11.0),
                    theme::DIM,
                );
            }

            let total_ms = current_project.map_or(0, project_total_duration_ms);
            let span_ms = total_ms.max(10_000);
            let ms_to_x = |ms: u64| -> f32 {
                let ratio = (ms as f64 / span_ms as f64).clamp(0.0, 1.0) as f32;
                track_left + ratio * track_w
            };
            let x_to_ms = |x: f32| -> u64 {
                let ratio = ((x - track_left) / track_w.max(1.0)).clamp(0.0, 1.0) as f64;
                (ratio * span_ms as f64).round() as u64
            };

            // 绘制时间标尺刻度
            let step_ms = choose_ruler_step_ms(span_ms);
            let mut tick = 0u64;
            while tick <= span_ms {
                let x = ms_to_x(tick);
                painter.line_segment(
                    [pos2(x, ruler_rect.bottom() - 8.0), pos2(x, ruler_rect.bottom())],
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(185, 184, 232, 110)),
                );
                let secs = tick / 1000;
                painter.text(
                    pos2(x + 3.0, ruler_rect.top() + 4.0),
                    egui::Align2::LEFT_TOP,
                    format!("{secs}s"),
                    FontId::monospace(9.5),
                    theme::FAINT,
                );
                // 极淡纵向网格
                painter.line_segment(
                    [pos2(x, v1_rect.top()), pos2(x, a1_rect.bottom())],
                    Stroke::new(0.8, Color32::from_rgba_unmultiplied(170, 174, 224, 16)),
                );
                tick = tick.saturating_add(step_ms);
            }

            // 标尺点击/拖拽移动播放头（严格夹紧在 [0, total_ms]，仅未命中帧环时发独立 Scrub 补帧）
            let ruler_resp = ui.interact(
                ruler_rect,
                ui.id().with("nle_timeline_ruler"),
                Sense::click_and_drag(),
            );
            if ruler_resp.clicked() || ruler_resp.dragged() {
                let pointer_opt = ruler_resp
                    .interact_pointer_pos()
                    .or_else(|| ui.ctx().pointer_hover_pos());
                if let Some(pointer) = pointer_opt {
                    let next_ms = x_to_ms(pointer.x).min(total_ms);
                    state.playhead_ms = next_ms;
                    state.playhead_frac_ms = next_ms as f64;
                    state.playing = false;
                    if let Some(p) = current_project {
                        let moved_far = state
                            .last_preview_sent_ms
                            .map_or(true, |last| next_ms.abs_diff(last) >= 120);
                        if ruler_resp.clicked() || moved_far {
                            state.last_preview_sent_ms = Some(next_ms);
                            maybe_request_scrub_frame(ctx, p, next_ms, actions);
                        }
                    }
                }
            }
            if ruler_resp.drag_stopped() {
                if let Some(p) = current_project {
                    state.last_preview_sent_ms = Some(state.playhead_ms);
                    maybe_request_scrub_frame(ctx, p, state.playhead_ms, actions);
                }
            }
            if ruler_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }

            if let Some(project) = current_project {
                // ── V1 视频主轨片段块（与转场重叠布局严格一致） + 入场转场菱形徽章 ──
                let (spans, _) = compute_v1_layout(&project.clips, project.canvas_fps);
                let mut junctions: Vec<(f32, usize, VideoTransitionKind, u64)> = Vec::new();
                for span in &spans {
                    let idx = span.clip_idx;
                    let clip = &project.clips[idx];
                    let dur = span.duration_ms;
                    let x0 = ms_to_x(span.start_ms);
                    let x1 = ms_to_x(span.end_ms).max(x0 + 26.0).min(v1_rect.right());
                    let clip_rect = Rect::from_min_max(
                        pos2(x0 + 1.5, v1_rect.top() + 3.0),
                        pos2((x1 - 1.5).max(x0 + 12.0), v1_rect.bottom() - 3.0),
                    );
                    let selected = state.selected_clip_id.as_deref() == Some(clip.id.as_str());
                    let resp = ui.interact(
                        clip_rect,
                        ui.id().with(("v1_clip", &clip.id)),
                        Sense::click(),
                    );

                    let base_col = match clip.kind.as_str() {
                        "image" => Color32::from_rgba_unmultiplied(158, 128, 240, 175),
                        "html_anim" => Color32::from_rgba_unmultiplied(74, 198, 168, 175),
                        _ => Color32::from_rgba_unmultiplied(112, 146, 248, 175),
                    };
                    let fill = if selected {
                        Color32::from_rgba_unmultiplied(
                            base_col.r().saturating_add(24),
                            base_col.g().saturating_add(20),
                            base_col.b().saturating_add(16),
                            225,
                        )
                    } else if resp.hovered() {
                        Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 205)
                    } else {
                        base_col
                    };

                    painter.rect_filled(clip_rect, CornerRadius::same(7), fill);
                    // 顶部 1px 玻璃高光
                    painter.line_segment(
                        [
                            pos2(clip_rect.left() + 6.0, clip_rect.top() + 1.0),
                            pos2(clip_rect.right() - 6.0, clip_rect.top() + 1.0),
                        ],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 115)),
                    );
                    painter.rect_stroke(
                        clip_rect,
                        CornerRadius::same(7),
                        Stroke::new(
                            if selected { 1.8 } else { 1.0 },
                            if selected {
                                Color32::WHITE
                            } else {
                                Color32::from_rgba_unmultiplied(240, 238, 255, 108)
                            },
                        ),
                        StrokeKind::Inside,
                    );

                    // 若存在入场转场重叠，绘制柔和紫罗兰叠影指示带
                    if idx >= 1 && span.transition_overlap_ms > 0 {
                        let ov_x1 = ms_to_x(span.start_ms.saturating_add(span.transition_overlap_ms))
                            .min(clip_rect.right());
                        if ov_x1 > clip_rect.left() + 2.0 {
                            let ov_rect = Rect::from_min_max(
                                pos2(clip_rect.left(), clip_rect.top() + 1.0),
                                pos2(ov_x1, clip_rect.bottom() - 1.0),
                            );
                            painter.rect_filled(
                                ov_rect,
                                CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 },
                                Color32::from_rgba_unmultiplied(198, 168, 255, 84),
                            );
                        }
                    }

                    // 片内名称、时长与角标
                    let cp = painter.with_clip_rect(clip_rect.shrink(4.0));
                    cp.text(
                        clip_rect.left_top() + vec2(6.0, 5.0),
                        egui::Align2::LEFT_TOP,
                        truncate_chars(&clip.name, 14),
                        FontId::proportional(11.0),
                        Color32::WHITE,
                    );
                    let mut meta_parts = vec![format!("{:.1}s", (dur as f64) / 1000.0)];
                    if (clip.speed - 1.0).abs() > 0.02 {
                        meta_parts.push(format!("{:.2}x", clip.speed));
                    }
                    let preset = VideoFilterPreset::from_slug(&clip.preset);
                    if preset != VideoFilterPreset::None {
                        meta_parts.push(preset.label().to_owned());
                    }
                    let kb = KenBurnsMotion::from_slug(&clip.ken_burns);
                    if kb != KenBurnsMotion::None {
                        meta_parts.push(kb.label().to_owned());
                    }
                    cp.text(
                        clip_rect.left_bottom() + vec2(6.0, -5.0),
                        egui::Align2::LEFT_BOTTOM,
                        meta_parts.join(" · "),
                        FontId::proportional(9.5),
                        Color32::from_rgba_unmultiplied(240, 240, 255, 215),
                    );

                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        state.selected_clip_id = Some(clip.id.clone());
                        sync_inspector_from_clip(state, clip);
                    }

                    // 入场转场菱形绑定在 clips[idx]（idx >= 1）的入场衔接处
                    if idx >= 1 {
                        let tr_kind = VideoTransitionKind::from_slug(&clip.transition_kind);
                        let jx = ms_to_x(
                            span.start_ms
                                .saturating_add(span.transition_overlap_ms / 2),
                        );
                        junctions.push((jx, idx, tr_kind, clip.transition_ms));
                    }
                }

                // 绘制相邻片段入场衔接发光菱形转场徽章（可点击直达对应片段的转场检视器）
                for (jx, target_idx, kind, tr_ms) in junctions {
                    let center = pos2(jx, v1_rect.center().y);
                    let has_tr = kind != VideoTransitionKind::None;
                    let j_resp = ui.interact(
                        Rect::from_center_size(center, vec2(20.0, 20.0)),
                        ui.id().with(("v1_junction", target_idx)),
                        Sense::click(),
                    );
                    let r = if has_tr {
                        if j_resp.hovered() { 8.5 } else { 7.5 }
                    } else if j_resp.hovered() {
                        6.2
                    } else {
                        5.0
                    };
                    let diamond = vec![
                        pos2(center.x, center.y - r),
                        pos2(center.x + r, center.y),
                        pos2(center.x, center.y + r),
                        pos2(center.x - r, center.y),
                    ];
                    if has_tr || j_resp.hovered() {
                        painter.circle_filled(
                            center,
                            r + 3.5,
                            Color32::from_rgba_unmultiplied(190, 152, 255, if has_tr { 86 } else { 52 }),
                        );
                    }
                    painter.add(egui::Shape::convex_polygon(
                        diamond,
                        if has_tr {
                            Color32::from_rgb(206, 178, 255)
                        } else {
                            Color32::from_rgba_unmultiplied(46, 50, 86, 225)
                        },
                        Stroke::new(
                            1.1,
                            if has_tr || j_resp.hovered() {
                                Color32::WHITE
                            } else {
                                Color32::from_rgba_unmultiplied(200, 204, 240, 130)
                            },
                        ),
                    ));
                    if j_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let clicked = j_resp.clicked();
                    if has_tr {
                        j_resp.on_hover_text(format!(
                            "片段 #{} 入场转场：{}（{tr_ms}ms）· 点击编辑",
                            target_idx + 1,
                            kind.label()
                        ));
                    } else {
                        j_resp.on_hover_text(format!(
                            "硬切 · 点击为片段 #{} 设置入场转场",
                            target_idx + 1
                        ));
                    }
                    if clicked {
                        if let Some(target_clip) = project.clips.get(target_idx) {
                            state.selected_clip_id = Some(target_clip.id.clone());
                            sync_inspector_from_clip(state, target_clip);
                            state.inspector_tab = TimelineInspectorTab::Motion;
                        }
                    }
                }

                // ── T1 字幕花字轨 ──
                for ov in &project.overlays {
                    let x0 = ms_to_x(ov.start_ms);
                    let x1 = ms_to_x(ov.end_ms).max(x0 + 24.0).min(t1_rect.right());
                    let r = Rect::from_min_max(
                        pos2(x0 + 1.0, t1_rect.top() + 3.0),
                        pos2((x1 - 1.0).max(x0 + 14.0), t1_rect.bottom() - 3.0),
                    );
                    let selected = state.selected_overlay_id.as_deref() == Some(ov.id.as_str());
                    let resp = ui.interact(r, ui.id().with(("t1_ov", &ov.id)), Sense::click());
                    painter.rect_filled(
                        r,
                        CornerRadius::same(6),
                        if selected {
                            Color32::from_rgba_unmultiplied(244, 204, 118, 215)
                        } else {
                            Color32::from_rgba_unmultiplied(216, 172, 92, 150)
                        },
                    );
                    painter.rect_stroke(
                        r,
                        CornerRadius::same(6),
                        Stroke::new(
                            if selected { 1.5 } else { 1.0 },
                            if selected { Color32::WHITE } else { theme::WARN },
                        ),
                        StrokeKind::Inside,
                    );
                    painter.with_clip_rect(r.shrink(4.0)).text(
                        pos2(r.left() + 6.0, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        truncate_chars(&ov.text, 16),
                        FontId::proportional(10.0),
                        Color32::from_rgb(20, 16, 12),
                    );
                    if resp.clicked() {
                        state.selected_overlay_id = Some(ov.id.clone());
                        state.inspector_tab = TimelineInspectorTab::Overlays;
                        state.playhead_ms = ov.start_ms;
                    }
                }

                // ── A1 音频 / BGM 轨（带确定性音频波形竖线） ──
                for ac in &project.audio_clips {
                    let x0 = ms_to_x(ac.start_ms);
                    let x1 = ms_to_x(ac.start_ms.saturating_add(ac.duration_ms()))
                        .max(x0 + 30.0)
                        .min(a1_rect.right());
                    let r = Rect::from_min_max(
                        pos2(x0 + 1.0, a1_rect.top() + 3.0),
                        pos2((x1 - 1.0).max(x0 + 18.0), a1_rect.bottom() - 3.0),
                    );
                    let selected = state.selected_audio_id.as_deref() == Some(ac.id.as_str());
                    let resp = ui.interact(r, ui.id().with(("a1_clip", &ac.id)), Sense::click());
                    painter.rect_filled(
                        r,
                        CornerRadius::same(6),
                        if selected {
                            Color32::from_rgba_unmultiplied(84, 212, 178, 195)
                        } else {
                            Color32::from_rgba_unmultiplied(54, 168, 146, 138)
                        },
                    );
                    painter.rect_stroke(
                        r,
                        CornerRadius::same(6),
                        Stroke::new(
                            if selected { 1.5 } else { 1.0 },
                            if selected { Color32::WHITE } else { theme::OK },
                        ),
                        StrokeKind::Inside,
                    );

                    // 绘制确定性模拟音频波形竖线阵列
                    let wave_clip = painter.with_clip_rect(r.shrink2(vec2(4.0, 3.0)));
                    let mid_y = r.center().y;
                    let max_amp = (r.height() * 0.36).max(3.0);
                    let seed: u32 = ac
                        .id
                        .bytes()
                        .fold(2166136261u32, |h, b| h.wrapping_mul(16777619) ^ b as u32);
                    let mut wx = r.left() + 5.0;
                    let mut step_i = 0u32;
                    while wx < r.right() - 5.0 {
                        let h = wave_hash(seed.wrapping_add(step_i.wrapping_mul(37)));
                        let amp = (0.2 + 0.8 * h) * max_amp * ac.volume.clamp(0.15, 1.4);
                        wave_clip.line_segment(
                            [pos2(wx, mid_y - amp), pos2(wx, mid_y + amp)],
                            Stroke::new(1.4, Color32::from_rgba_unmultiplied(222, 255, 244, 156)),
                        );
                        wx += 3.5;
                        step_i = step_i.wrapping_add(1);
                    }
                    wave_clip.text(
                        pos2(r.left() + 6.0, r.top() + 3.0),
                        egui::Align2::LEFT_TOP,
                        format!(
                            "{} ({}%)",
                            truncate_chars(&ac.name, 14),
                            (ac.volume * 100.0).round() as i32
                        ),
                        FontId::proportional(9.5),
                        Color32::WHITE,
                    );

                    // 右键点击音轨删除或选中后点右上角小叉
                    if selected && r.width() > 48.0 {
                        let del_r = Rect::from_min_size(
                            pos2(r.right() - 28.0, r.top() + 3.0),
                            vec2(24.0, 14.0),
                        );
                        let del_resp = ui.interact(
                            del_r,
                            ui.id().with(("a1_del", &ac.id)),
                            Sense::click(),
                        );
                        painter.rect_filled(
                            del_r,
                            CornerRadius::same(4),
                            Color32::from_rgba_unmultiplied(16, 18, 36, 210),
                        );
                        painter.text(
                            del_r.center(),
                            egui::Align2::CENTER_CENTER,
                            "删",
                            FontId::proportional(9.0),
                            theme::ERR,
                        );
                        if del_resp.clicked() {
                            actions.push(VideoStudioAction::ApplyEdit {
                                project_id: project.id.clone(),
                                edit_json: build_edit_remove_audio(&ac.id),
                            });
                            state.selected_audio_id = None;
                        }
                    }
                    if resp.clicked() {
                        state.selected_audio_id = Some(ac.id.clone());
                    }
                }
            }

            // ── 全局贯通发光红紫播放头（Playhead）与顶部三角游标 ──
            let px = ms_to_x(state.playhead_ms);
            // 外发光竖带
            painter.line_segment(
                [pos2(px, ruler_rect.top() + 10.0), pos2(px, a1_rect.bottom())],
                Stroke::new(5.0, Color32::from_rgba_unmultiplied(236, 108, 198, 62)),
            );
            // 核心高亮细线
            painter.line_segment(
                [pos2(px, ruler_rect.top() + 10.0), pos2(px, a1_rect.bottom())],
                Stroke::new(1.6, Color32::from_rgb(255, 166, 224)),
            );
            // 顶部倒三角游标
            let head_pts = vec![
                pos2(px - 7.0, ruler_rect.top() + 2.0),
                pos2(px + 7.0, ruler_rect.top() + 2.0),
                pos2(px + 7.0, ruler_rect.top() + 9.0),
                pos2(px, ruler_rect.top() + 16.0),
                pos2(px - 7.0, ruler_rect.top() + 9.0),
            ];
            painter.add(egui::Shape::convex_polygon(
                head_pts,
                Color32::from_rgb(240, 120, 206),
                Stroke::new(1.0, Color32::WHITE),
            ));
        });
    theme::refract_after(ui, inner.response.rect);
}

// ─────────────────────────────── 2. AI 视频生成台（AiVideo） ───────────────────────────────

fn draw_ai_video_workspace(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let total_w = ui.available_width();
    let total_h = ui.available_height().max(500.0);
    let gap = 12.0_f32;
    let right_w = 340.0_f32.min((total_w * 0.36).max(270.0));
    let left_w = (total_w - right_w - gap).max(320.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // ── 左主区：协议、提示词、运镜芯片、参数与提交 ──
        ui.allocate_ui_with_layout(
            vec2(left_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_card().show(ui, |ui| {
                    ui.set_min_height((total_h - 34.0).max(400.0));
                    egui::ScrollArea::vertical()
                        .id_salt("ai_video_form_scroll")
                        .max_height((total_h - 36.0).max(380.0))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("云端 AI 视频生成台")
                                        .size(theme::text::TITLE)
                                        .strong()
                                        .color(theme::INK),
                                );
                                ui.label(
                                    RichText::new("支持文生视频与首尾帧图生视频，生成完毕可自动挂入当前剪辑工程")
                                        .size(theme::text::MICRO)
                                        .color(theme::FAINT),
                                );
                            });
                            ui.add_space(4.0);

                            // 渠道与模型行
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                                ui.label(RichText::new("渠道").size(theme::text::CAPTION).color(theme::DIM));
                                let selected_label = ctx
                                    .profiles
                                    .iter()
                                    .find(|p| p.id == state.ai_profile_id)
                                    .map(|p| format!("{} ({})", p.label, p.provider))
                                    .unwrap_or_else(|| {
                                        if ctx.profiles.is_empty() {
                                            "尚未配置云端渠道".to_owned()
                                        } else {
                                            "选择渠道".to_owned()
                                        }
                                    });
                                egui::ComboBox::from_id_salt("ai_video_profile_combo")
                                    .selected_text(RichText::new(selected_label).size(11.5))
                                    .width(210.0)
                                    .show_ui(ui, |ui| {
                                        for p in ctx.profiles {
                                            let chosen = state.ai_profile_id == p.id;
                                            if ui
                                                .selectable_label(
                                                    chosen,
                                                    format!("{} · {}", p.label, p.provider),
                                                )
                                                .clicked()
                                            {
                                                state.ai_profile_id = p.id.to_owned();
                                                state.ai_model = p.default_model.to_owned();
                                            }
                                        }
                                    });

                                ui.label(RichText::new("视频模型").size(theme::text::CAPTION).color(theme::DIM));
                                ui.allocate_ui(vec2(210.0, 28.0), |ui| {
                                    theme::glass_sunken()
                                        .inner_margin(Margin::symmetric(8, 4))
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut state.ai_model)
                                                    .hint_text("如 sora-2 / veo-3 / kling-v2")
                                                    .background_color(Color32::TRANSPARENT)
                                                    .text_color(theme::INK)
                                                    .frame(false)
                                                    .desired_width(f32::INFINITY),
                                            );
                                        });
                                });
                            });

                            // 该渠道已发现的模型快捷芯片
                            if let Some(prof) =
                                ctx.profiles.iter().find(|p| p.id == state.ai_profile_id)
                            {
                                if !prof.models.is_empty() {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                                        for m in prof.models.iter().take(8) {
                                            if theme::pill_button(
                                                ui,
                                                &truncate_chars(m, 22),
                                                state.ai_model == *m,
                                                vec2(60.0, 22.0),
                                            )
                                            .clicked()
                                            {
                                                state.ai_model = m.clone();
                                            }
                                        }
                                    });
                                }
                            }

                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("上游接口协议")
                                    .size(theme::text::CAPTION)
                                    .strong()
                                    .color(theme::ACCENT),
                            );
                            ui.add_space(3.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                for proto in VideoProtocol::ALL {
                                    if theme::pill_button(
                                        ui,
                                        proto.label(),
                                        state.ai_protocol == proto,
                                        vec2(88.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.ai_protocol = proto;
                                    }
                                }
                            });

                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("视频画面与运镜提示词")
                                    .size(theme::text::CAPTION)
                                    .strong()
                                    .color(theme::INK),
                            );
                            ui.add_space(3.0);
                            theme::glass_sunken().show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut state.ai_prompt)
                                        .desired_rows(2)
                                        .hint_text("描述主体动作、光影流转、镜头运动与电影质感…")
                                        .background_color(Color32::TRANSPARENT)
                                        .text_color(theme::INK)
                                        .frame(false)
                                        .desired_width(f32::INFINITY),
                                );
                            });

                            ui.add_space(5.0);
                            ui.label(
                                RichText::new("运镜词韵一键芯片")
                                    .size(10.5)
                                    .color(theme::LAVENDER),
                            );
                            ui.add_space(3.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                for chip in [
                                    "电影推镜",
                                    "环绕航拍",
                                    "慢动作升格",
                                    "柔和月光摇镜",
                                    "粒子飘散",
                                    "延时星空",
                                ] {
                                    let active = state.ai_prompt.contains(chip);
                                    if theme::pill_button(ui, chip, active, vec2(74.0, 23.0))
                                        .clicked()
                                    {
                                        toggle_chip(&mut state.ai_prompt, chip);
                                    }
                                }
                            });

                            ui.add_space(5.0);
                            ui.label(
                                RichText::new("负面排除词（可选）")
                                    .size(10.5)
                                    .color(theme::FAINT),
                            );
                            theme::glass_sunken()
                                .inner_margin(Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut state.ai_negative_prompt)
                                            .hint_text("例如：画面撕裂、模糊闪烁、水印文字")
                                            .background_color(Color32::TRANSPARENT)
                                            .text_color(theme::INK)
                                            .frame(false)
                                            .desired_width(f32::INFINITY),
                                    );
                                });

                            ui.add_space(6.0);
                            // 时长 / 画幅 / 帧率 / 音效 / 自动挂入工程
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                                ui.label(RichText::new("时长").size(11.0).color(theme::DIM));
                                for sec in [4u32, 5, 8, 10] {
                                    if theme::pill_button(
                                        ui,
                                        &format!("{sec}s"),
                                        state.ai_duration_secs == sec,
                                        vec2(44.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.ai_duration_secs = sec;
                                    }
                                }
                                ui.separator();
                                ui.label(RichText::new("画幅").size(11.0).color(theme::DIM));
                                for ratio in ["16:9", "9:16", "1:1"] {
                                    if theme::pill_button(
                                        ui,
                                        ratio,
                                        state.ai_aspect_ratio == ratio,
                                        vec2(48.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.ai_aspect_ratio = ratio.to_owned();
                                    }
                                }
                                ui.separator();
                                ui.label(RichText::new("帧率").size(11.0).color(theme::DIM));
                                for fps in [24u32, 30] {
                                    if theme::pill_button(
                                        ui,
                                        &format!("{fps}fps"),
                                        state.ai_fps == fps,
                                        vec2(52.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.ai_fps = fps;
                                    }
                                }
                            });

                            ui.add_space(5.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(&mut state.ai_generate_audio, "同步生成环境音效 / 配乐");
                                ui.checkbox(
                                    &mut state.ai_attach_to_project,
                                    "生成完成后自动加入当前工程时间线",
                                );
                            });

                            ui.add_space(6.0);
                            let can_submit = !state.ai_profile_id.trim().is_empty()
                                && !state.ai_prompt.trim().is_empty();
                            if theme::primary_button(
                                ui,
                                "发起 AI 视频生成",
                                can_submit,
                                vec2(220.0, 34.0),
                            )
                            .clicked()
                            {
                                let payload = build_ai_video_payload(state, current_project);
                                actions.push(VideoStudioAction::GenerateAiVideo { payload });
                                state.notice = "已提交云端 AI 视频生成任务…".to_owned();
                            }

                            // 任务进度卡
                            if ctx.ai_job_status.is_some() || ctx.ai_job_progress.is_some() {
                                ui.add_space(10.0);
                                draw_progress_card(
                                    ui,
                                    "AI 视频任务进度",
                                    ctx.ai_job_status.unwrap_or("正在处理中…"),
                                    ctx.ai_job_progress,
                                    theme::ACCENT,
                                );
                            }
                        });
                });
                theme::refract_after(ui, inner.response.rect);
            },
        );

        // ── 右侧区：首帧 / 尾帧图库选择器 ──
        ui.allocate_ui_with_layout(
            vec2(right_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_card().show(ui, |ui| {
                    ui.set_min_height((total_h - 34.0).max(400.0));
                    ui.label(
                        RichText::new("首帧 / 尾帧参考图")
                            .size(theme::text::SUBTITLE)
                            .strong()
                            .color(theme::INK),
                    );
                    ui.label(
                        RichText::new("先点选下方槽位，再点击图库作品完成绑定")
                            .size(theme::text::MICRO)
                            .color(theme::FAINT),
                    );
                    ui.add_space(8.0);

                    // 两个大参考帧槽
                    ui.horizontal(|ui| {
                        let slot_w = ((ui.available_width() - 8.0) * 0.5).max(110.0);
                        if draw_keyframe_slot(
                            ui,
                            "首帧（起势）",
                            state.ai_frame_picker_slot == 0,
                            &mut state.ai_first_frame,
                            ctx.gallery,
                            slot_w,
                        ) {
                            state.ai_frame_picker_slot = 0;
                        }
                        ui.add_space(8.0);
                        if draw_keyframe_slot(
                            ui,
                            "尾帧（收尾）",
                            state.ai_frame_picker_slot == 1,
                            &mut state.ai_last_frame,
                            ctx.gallery,
                            slot_w,
                        ) {
                            state.ai_frame_picker_slot = 1;
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let slot_hint = if state.ai_frame_picker_slot == 0 {
                        "当前绑定目标：首帧"
                    } else {
                        "当前绑定目标：尾帧"
                    };
                    ui.label(RichText::new(slot_hint).size(11.0).color(theme::LAVENDER));
                    ui.add_space(6.0);

                    let list_h = (ui.available_height() - 6.0).max(160.0);
                    egui::ScrollArea::vertical()
                        .id_salt("ai_video_gallery_picker")
                        .max_height(list_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let images: Vec<&VideoGalleryItem<'_>> = ctx
                                .gallery
                                .iter()
                                .filter(|g| !g.media_type.starts_with("video/"))
                                .collect();
                            if images.is_empty() {
                                ui.label(
                                    RichText::new("图库暂无静态图片，可先生成图片后在此指定首尾帧。")
                                        .size(11.0)
                                        .color(theme::FAINT),
                                );
                                return;
                            }
                            let gap = 6.0_f32;
                            let col_w = ((ui.available_width() - gap) * 0.5).max(96.0);
                            for row in images.chunks(2) {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for item in row {
                                        let (r, resp) = ui.allocate_exact_size(
                                            vec2(col_w, col_w * 0.78),
                                            Sense::click(),
                                        );
                                        let painter = ui.painter();
                                        painter.rect_filled(r, CornerRadius::same(8), theme::GLASS_LO);
                                        if let Some(tex) = item.texture {
                                            theme::paint_rounded_image(
                                                painter,
                                                tex.id(),
                                                r.shrink(1.0),
                                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                                7,
                                                theme::GLASS_LO,
                                            );
                                        }
                                        let is_first = state
                                            .ai_first_frame
                                            .as_ref()
                                            .is_some_and(|f| f.1 == item.asset_id);
                                        let is_last = state
                                            .ai_last_frame
                                            .as_ref()
                                            .is_some_and(|f| f.1 == item.asset_id);
                                        let stroke_col = if is_first {
                                            theme::ACCENT
                                        } else if is_last {
                                            theme::LAVENDER
                                        } else if resp.hovered() {
                                            Color32::WHITE
                                        } else {
                                            theme::EDGE
                                        };
                                        painter.rect_stroke(
                                            r,
                                            CornerRadius::same(8),
                                            Stroke::new(
                                                if is_first || is_last { 2.0 } else { 1.0 },
                                                stroke_col,
                                            ),
                                            StrokeKind::Inside,
                                        );
                                        if is_first || is_last {
                                            let tag = Rect::from_min_size(
                                                r.left_top() + vec2(5.0, 5.0),
                                                vec2(36.0, 17.0),
                                            );
                                            painter.rect_filled(
                                                tag,
                                                CornerRadius::same(5),
                                                Color32::from_rgba_unmultiplied(16, 18, 44, 224),
                                            );
                                            painter.text(
                                                tag.center(),
                                                egui::Align2::CENTER_CENTER,
                                                if is_first { "首帧" } else { "尾帧" },
                                                FontId::proportional(9.5),
                                                stroke_col,
                                            );
                                        }
                                        if resp.hovered() {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        if resp.clicked() {
                                            let entry = (
                                                item.job_id.to_owned(),
                                                item.asset_id.to_owned(),
                                                item.label.to_owned(),
                                            );
                                            if state.ai_frame_picker_slot == 0 {
                                                state.ai_first_frame = Some(entry);
                                            } else {
                                                state.ai_last_frame = Some(entry);
                                            }
                                        }
                                    }
                                });
                                ui.add_space(gap);
                            }
                        });
                });
                theme::refract_after(ui, inner.response.rect);
            },
        );
    });
}

fn draw_keyframe_slot(
    ui: &mut egui::Ui,
    title: &str,
    active_target: bool,
    bound: &mut Option<(String, String, String)>,
    gallery: &[VideoGalleryItem<'_>],
    width: f32,
) -> bool {
    let mut clicked = false;
    ui.vertical(|ui| {
        ui.set_width(width);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, 96.0), Sense::click());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(10), theme::GLASS_LO);

        if let Some((_, aid, lbl)) = bound.as_ref() {
            if let Some(tex) = gallery
                .iter()
                .find(|g| g.asset_id == aid)
                .and_then(|g| g.texture)
            {
                theme::paint_rounded_image(
                    painter,
                    tex.id(),
                    rect.shrink(1.0),
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    9,
                    theme::GLASS_LO,
                );
            }
            let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 20.0), rect.max);
            painter.rect_filled(
                bar,
                CornerRadius { nw: 0, ne: 0, sw: 10, se: 10 },
                Color32::from_rgba_unmultiplied(12, 14, 34, 212),
            );
            painter.text(
                bar.center(),
                egui::Align2::CENTER_CENTER,
                truncate_chars(lbl, 11),
                FontId::proportional(9.5),
                theme::INK,
            );
        } else {
            painter.text(
                rect.center() - vec2(0.0, 8.0),
                egui::Align2::CENTER_CENTER,
                title,
                FontId::proportional(11.5),
                if active_target { theme::INK } else { theme::DIM },
            );
            painter.text(
                rect.center() + vec2(0.0, 10.0),
                egui::Align2::CENTER_CENTER,
                "未绑定",
                FontId::proportional(10.0),
                theme::FAINT,
            );
        }
        painter.rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(
                if active_target { 1.8 } else { 1.0 },
                if active_target { theme::ACCENT } else { theme::EDGE },
            ),
            StrokeKind::Inside,
        );
        if resp.clicked() {
            clicked = true;
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(title)
                    .size(10.0)
                    .color(if active_target { theme::ACCENT } else { theme::FAINT }),
            );
            if bound.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("清空").size(10.0).color(theme::ERR))
                                .frame(false),
                        )
                        .clicked()
                    {
                        *bound = None;
                    }
                });
            }
        });
    });
    clicked
}

/// 构造 `POST /api/v1/video/generate` 严格对齐 `studio_api::VideoGenerateRequest` 的 JSON 载荷。
pub fn build_ai_video_payload(
    state: &VideoStudioState,
    current_project: Option<&VideoProjectView>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("profileId".to_owned(), json!(state.ai_profile_id.trim()));
    if !state.ai_model.trim().is_empty() {
        obj.insert("model".to_owned(), json!(state.ai_model.trim()));
    }
    obj.insert("prompt".to_owned(), json!(state.ai_prompt.trim()));
    if !state.ai_negative_prompt.trim().is_empty() {
        obj.insert(
            "negativePrompt".to_owned(),
            json!(state.ai_negative_prompt.trim()),
        );
    }
    obj.insert("durationSeconds".to_owned(), json!(state.ai_duration_secs));
    obj.insert("aspectRatio".to_owned(), json!(state.ai_aspect_ratio));
    obj.insert("fps".to_owned(), json!(state.ai_fps));
    obj.insert("generateAudio".to_owned(), json!(state.ai_generate_audio));
    obj.insert("protocol".to_owned(), json!(state.ai_protocol.slug()));
    if let Some((jid, aid, _)) = &state.ai_first_frame {
        obj.insert("firstFrameJobId".to_owned(), json!(jid));
        obj.insert("firstFrameAssetId".to_owned(), json!(aid));
    }
    if let Some((jid, aid, _)) = &state.ai_last_frame {
        obj.insert("lastFrameJobId".to_owned(), json!(jid));
        obj.insert("lastFrameAssetId".to_owned(), json!(aid));
    }
    if state.ai_attach_to_project {
        if let Some(proj) = current_project {
            obj.insert("attachToProjectId".to_owned(), json!(proj.id));
        }
    }
    Value::Object(obj)
}

// ─────────────────────────────── 3. HTML 代码动画台（HtmlMotion） ───────────────────────────────

fn draw_html_motion_workspace(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let total_w = ui.available_width();
    let total_h = ui.available_height().max(500.0);
    let gap = 10.0_f32;
    let left_w = 244.0_f32.min((total_w * 0.24).max(204.0));
    let right_w = 276.0_f32.min((total_w * 0.27).max(232.0));
    let center_w = (total_w - left_w - right_w - gap * 2.0).max(280.0);

    let fallback_list;
    let templates: &[HtmlTemplateView] = if ctx.html_templates.is_empty() {
        fallback_list = fallback_html_templates();
        &fallback_list
    } else {
        ctx.html_templates
    };

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // ── 左栏：支持 10 套工业动画模板卡片（后端拉取自动覆盖全部 10 套） ──
        ui.allocate_ui_with_layout(
            vec2(left_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_card()
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_height((total_h - 22.0).max(380.0));
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("内置动画模板（{}）", templates.len()))
                                    .size(theme::text::CAPTION)
                                    .strong()
                                    .color(theme::INK),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("拉取 Core 模板")
                                                    .size(10.0)
                                                    .color(theme::ACCENT),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        actions.push(VideoStudioAction::LoadHtmlTemplates);
                                    }
                                },
                            );
                        });
                        if ctx.html_templates.is_empty() {
                            ui.label(
                                RichText::new("当前展示本地兜底模板，点击右上角即可同步 Core 全部 10 套模板")
                                    .size(10.0)
                                    .color(theme::FAINT),
                            );
                        }
                        ui.add_space(6.0);

                        let list_h = (total_h - 68.0).max(260.0);
                        egui::ScrollArea::vertical()
                            .id_salt("html_anim_tpl_scroll")
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for tpl in templates {
                                    let active = state.html_selected_template_id == tpl.id;
                                    let card_w = ui.available_width();
                                    let (rect, resp) =
                                        ui.allocate_exact_size(vec2(card_w, 84.0), Sense::click());
                                    let painter = ui.painter();
                                    painter.rect_filled(
                                        rect,
                                        CornerRadius::same(10),
                                        if active {
                                            Color32::from_rgba_unmultiplied(128, 122, 236, 98)
                                        } else if resp.hovered() {
                                            theme::GLASS_HI
                                        } else {
                                            theme::GLASS_LO
                                        },
                                    );
                                    painter.rect_stroke(
                                        rect,
                                        CornerRadius::same(10),
                                        Stroke::new(
                                            1.0,
                                            if active { theme::LAVENDER } else { theme::EDGE },
                                        ),
                                        StrokeKind::Inside,
                                    );
                                    let cp = painter.with_clip_rect(rect.shrink(6.0));
                                    cp.text(
                                        rect.left_top() + vec2(10.0, 8.0),
                                        egui::Align2::LEFT_TOP,
                                        truncate_chars(&tpl.name, 14),
                                        FontId::proportional(12.0),
                                        theme::INK,
                                    );
                                    cp.text(
                                        rect.left_top() + vec2(10.0, 26.0),
                                        egui::Align2::LEFT_TOP,
                                        format!(
                                            "{} · {}×{} · {:.1}s",
                                            tpl.category,
                                            tpl.width,
                                            tpl.height,
                                            (tpl.duration_ms as f64) / 1000.0
                                        ),
                                        FontId::proportional(10.0),
                                        theme::ACCENT,
                                    );
                                    let desc_galley = painter.layout(
                                        tpl.description.clone(),
                                        FontId::proportional(9.8),
                                        theme::FAINT,
                                        (rect.width() - 20.0).max(80.0),
                                    );
                                    cp.galley(
                                        rect.left_top() + vec2(10.0, 44.0),
                                        desc_galley,
                                        theme::FAINT,
                                    );
                                    if resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if resp.clicked() {
                                        state.html_selected_template_id = tpl.id.clone();
                                        state.html_title = tpl.name.clone();
                                        state.html_code = tpl.html.clone();
                                        state.html_width = tpl.width;
                                        state.html_height = tpl.height;
                                        state.html_fps = tpl.fps;
                                        state.html_duration_ms = tpl.duration_ms;
                                        state.notice = format!("已载入代码动画模板「{}」", tpl.name);
                                    }
                                    ui.add_space(6.0);
                                }
                            });
                    });
                theme::refract_after(ui, inner.response.rect);
            },
        );

        // ── 中栏：暗色等宽 HTML/CSS/Canvas 编辑器 ──
        ui.allocate_ui_with_layout(
            vec2(center_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_raised()
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_height((total_h - 22.0).max(380.0));
                        let lines = state.html_code.lines().count();
                        let bytes = state.html_code.len();
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("HTML / CSS / Canvas 动画代码")
                                    .size(theme::text::CAPTION)
                                    .strong()
                                    .color(theme::INK),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{lines} 行 · {bytes} 字节"))
                                            .size(10.5)
                                            .monospace()
                                            .color(theme::FAINT),
                                    );
                                },
                            );
                        });
                        ui.add_space(4.0);
                        theme::glass_sunken()
                            .inner_margin(Margin::symmetric(10, 5))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(
                                        "提示：实现 window.__STUDIO_SEEK__(tMs, frame, total) 即可由无头 Chromium 确定性逐帧捕捉，零掉帧",
                                    )
                                    .size(10.5)
                                    .color(theme::LAVENDER),
                                );
                            });
                        ui.add_space(6.0);

                        let editor_h = (total_h - 100.0).max(260.0);
                        theme::glass_sunken()
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                egui::ScrollArea::both()
                                    .id_salt("html_anim_code_editor_scroll")
                                    .max_height(editor_h)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut state.html_code)
                                                .code_editor()
                                                .desired_rows(24)
                                                .desired_width(f32::INFINITY)
                                                .background_color(Color32::TRANSPARENT)
                                                .text_color(theme::INK)
                                                .frame(false),
                                        );
                                    });
                            });
                    });
                theme::refract_after(ui, inner.response.rect);
            },
        );

        // ── 右栏：渲染规格与合成按钮 ──
        ui.allocate_ui_with_layout(
            vec2(right_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_card()
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_height((total_h - 24.0).max(380.0));
                        egui::ScrollArea::vertical()
                            .id_salt("html_anim_opts_scroll")
                            .max_height((total_h - 28.0).max(360.0))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("渲染参数配置")
                                        .size(theme::text::SUBTITLE)
                                        .strong()
                                        .color(theme::INK),
                                );
                                ui.add_space(8.0);

                                ui.label(RichText::new("动画标题").size(10.5).color(theme::FAINT));
                                theme::glass_sunken()
                                    .inner_margin(Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut state.html_title)
                                                .hint_text("输入输出动画标题")
                                                .background_color(Color32::TRANSPARENT)
                                                .text_color(theme::INK)
                                                .frame(false)
                                                .desired_width(f32::INFINITY),
                                        );
                                    });

                                ui.add_space(8.0);
                                ui.label(RichText::new("分辨率预设").size(10.5).color(theme::ACCENT));
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                                    for (lbl, w, h) in [
                                        ("1280×720", 1280u32, 720u32),
                                        ("1920×1080", 1920, 1080),
                                        ("1080×1920", 1080, 1920),
                                        ("1024×1024", 1024, 1024),
                                    ] {
                                        let active = state.html_width == w && state.html_height == h;
                                        if theme::pill_button(ui, lbl, active, vec2(114.0, 24.0))
                                            .clicked()
                                        {
                                            state.html_width = w;
                                            state.html_height = h;
                                        }
                                    }
                                });

                                ui.add_space(8.0);
                                ui.label(RichText::new("帧率").size(10.5).color(theme::ACCENT));
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    for fps in [24u32, 30, 60] {
                                        if theme::pill_button(
                                            ui,
                                            &format!("{fps} fps"),
                                            state.html_fps == fps,
                                            vec2(72.0, 24.0),
                                        )
                                        .clicked()
                                        {
                                            state.html_fps = fps;
                                        }
                                    }
                                });

                                ui.add_space(8.0);
                                let mut dur_secs = (state.html_duration_ms as f32) / 1000.0;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("时长").size(10.5).color(theme::FAINT));
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut dur_secs, 1.0..=15.0)
                                                .suffix("s")
                                                .fixed_decimals(1),
                                        )
                                        .changed()
                                    {
                                        state.html_duration_ms =
                                            (dur_secs * 1000.0).round() as u64;
                                    }
                                });

                                let total_frames = ((state.html_duration_ms as f64 / 1000.0)
                                    * state.html_fps as f64)
                                    .ceil()
                                    as u64;
                                let frames_ok = total_frames <= 900;
                                ui.label(
                                    RichText::new(format!(
                                        "预计总帧数：{total_frames} 帧（上限 900 帧）"
                                    ))
                                    .size(10.5)
                                    .color(if frames_ok { theme::DIM } else { theme::ERR }),
                                );

                                ui.add_space(8.0);
                                ui.label(RichText::new("封装格式").size(10.5).color(theme::ACCENT));
                                ui.horizontal(|ui| {
                                    if theme::pill_button(
                                        ui,
                                        "MP4 (H.264)",
                                        state.html_format == "mp4",
                                        vec2(114.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.html_format = "mp4".to_owned();
                                        state.html_transparent = false;
                                    }
                                    if theme::pill_button(
                                        ui,
                                        "WebM (VP9)",
                                        state.html_format == "webm",
                                        vec2(114.0, 24.0),
                                    )
                                    .clicked()
                                    {
                                        state.html_format = "webm".to_owned();
                                    }
                                });

                                ui.add_space(6.0);
                                if ui
                                    .checkbox(&mut state.html_transparent, "启用透明背景通道（WebM）")
                                    .changed()
                                    && state.html_transparent
                                {
                                    state.html_format = "webm".to_owned();
                                }
                                ui.checkbox(
                                    &mut state.html_attach_to_project,
                                    "渲染后自动插进当前时间线",
                                );

                                ui.add_space(12.0);
                                let can_render = !state.html_code.trim().is_empty() && frames_ok;
                                if theme::primary_button(
                                    ui,
                                    "Chromium + FFmpeg 渲染成片",
                                    can_render,
                                    vec2(ui.available_width(), 36.0),
                                )
                                .clicked()
                                {
                                    let payload = build_html_anim_payload(state, current_project);
                                    actions.push(VideoStudioAction::RenderHtmlAnimation { payload });
                                    state.notice = "已启动无头 Chromium 逐帧渲染与 FFmpeg 合成…".to_owned();
                                }

                                if ctx.html_job_status.is_some() || ctx.html_job_progress.is_some() {
                                    ui.add_space(10.0);
                                    draw_progress_card(
                                        ui,
                                        "代码动画渲染进度",
                                        ctx.html_job_status.unwrap_or("正在逐帧渲染…"),
                                        ctx.html_job_progress,
                                        theme::OK,
                                    );
                                }
                            });
                    });
                theme::refract_after(ui, inner.response.rect);
            },
        );
    });
}

/// 构造 `POST /api/v1/video/html-animation/render` 严格对齐 `studio_api::HtmlAnimationRenderRequest` 的 JSON。
pub fn build_html_anim_payload(
    state: &VideoStudioState,
    current_project: Option<&VideoProjectView>,
) -> Value {
    let mut obj = serde_json::Map::new();
    if !state.html_title.trim().is_empty() {
        obj.insert("title".to_owned(), json!(state.html_title.trim()));
    }
    obj.insert("html".to_owned(), json!(state.html_code));
    obj.insert("width".to_owned(), json!(state.html_width));
    obj.insert("height".to_owned(), json!(state.html_height));
    obj.insert("fps".to_owned(), json!(state.html_fps));
    obj.insert("durationMs".to_owned(), json!(state.html_duration_ms));
    obj.insert("format".to_owned(), json!(state.html_format));
    obj.insert("transparent".to_owned(), json!(state.html_transparent));
    if state.html_attach_to_project {
        if let Some(proj) = current_project {
            obj.insert("attachToProjectId".to_owned(), json!(proj.id));
        }
    }
    Value::Object(obj)
}

// ─────────────────────────────── 4. 导出与工程中心（ExportHub） ───────────────────────────────

fn draw_export_hub_workspace(
    ui: &mut egui::Ui,
    state: &mut VideoStudioState,
    ctx: &VideoStudioContext<'_>,
    current_project: Option<&VideoProjectView>,
    actions: &mut Vec<VideoStudioAction>,
) {
    let total_w = ui.available_width();
    let total_h = ui.available_height().max(480.0);
    let gap = 12.0_f32;
    let right_w = 340.0_f32.min((total_w * 0.36).max(270.0));
    let left_w = (total_w - right_w - gap).max(320.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // ── 左主区：当前工程总览与工业级 FFmpeg 合成导出 ──
        ui.allocate_ui_with_layout(
            vec2(left_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_raised().show(ui, |ui| {
                    ui.set_min_height((total_h - 34.0).max(380.0));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("导出与成片合成中心")
                                .size(theme::text::TITLE)
                                .strong()
                                .color(theme::INK),
                        );
                        if let Some(hw_name) = ctx.hw_display_name {
                            ui.add_space(6.0);
                            let hw_col = if ctx.hw_accelerated { theme::OK } else { theme::DIM };
                            let hw_badge = if ctx.hw_accelerated {
                                format!("⚡ 硬件编码加速 · {hw_name}")
                            } else {
                                format!("编码器 · {hw_name}")
                            };
                            theme::glass_sunken()
                                .inner_margin(Margin::symmetric(10, 4))
                                .stroke(Stroke::new(
                                    1.0,
                                    if ctx.hw_accelerated {
                                        Color32::from_rgba_unmultiplied(110, 224, 190, 130)
                                    } else {
                                        theme::EDGE
                                    },
                                ))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(hw_badge)
                                            .size(11.0)
                                            .strong()
                                            .color(hw_col),
                                    );
                                });
                        }
                    });
                    ui.label(
                        RichText::new("自动编译全部滤镜、xfade 转场、花字字幕与多轨音频混音为高画质成片")
                            .size(theme::text::CAPTION)
                            .color(theme::FAINT),
                    );
                    ui.add_space(12.0);

                    // 本机导出能力检测与一键开启按钮
                    if !ctx.export_enabled || ctx.ffmpeg_available == Some(false) {
                        theme::glass_sunken()
                            .stroke(Stroke::new(1.0, theme::WARN))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(if !ctx.export_enabled {
                                            "Core 当前尚未开启本机 FFmpeg 视频导出开关。"
                                        } else {
                                            "未检测到可用的 FFmpeg 环境，请确认路径或尝试开启导出能力。"
                                        })
                                        .size(theme::text::BODY)
                                        .color(theme::WARN),
                                    );
                                    if theme::pill_button(
                                        ui,
                                        "开启本机 FFmpeg 导出",
                                        true,
                                        vec2(168.0, 28.0),
                                    )
                                    .clicked()
                                    {
                                        actions.push(VideoStudioAction::EnableVideoExport);
                                        state.notice = "正在请求 Core 开启本机 FFmpeg 导出…".to_owned();
                                    }
                                });
                            });
                        ui.add_space(12.0);
                    }

                    if let Some(proj) = current_project {
                        let total_ms = project_total_duration_ms(proj);
                        // 工程规格指标卡网格
                        theme::glass_sunken().show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("当前工程：{}", proj.name))
                                    .size(theme::text::SUBTITLE)
                                    .strong()
                                    .color(theme::INK),
                            );
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
                                draw_metric_chip(
                                    ui,
                                    "分辨率",
                                    &format!("{}×{}", proj.canvas_width, proj.canvas_height),
                                    theme::ACCENT,
                                );
                                draw_metric_chip(
                                    ui,
                                    "帧率",
                                    &format!("{} fps", proj.canvas_fps),
                                    theme::LAVENDER,
                                );
                                draw_metric_chip(
                                    ui,
                                    "总时长",
                                    &format_timecode(total_ms),
                                    theme::INK,
                                );
                                draw_metric_chip(
                                    ui,
                                    "视频片段",
                                    &format!("{} 段", proj.clips.len()),
                                    theme::ACCENT,
                                );
                                draw_metric_chip(
                                    ui,
                                    "花字字幕",
                                    &format!("{} 条", proj.overlays.len()),
                                    theme::WARN,
                                );
                                draw_metric_chip(
                                    ui,
                                    "音频轨道",
                                    &format!("{} 条", proj.audio_clips.len()),
                                    theme::OK,
                                );
                            });
                        });

                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("输出封装格式")
                                .size(theme::text::CAPTION)
                                .strong()
                                .color(theme::ACCENT),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if theme::pill_button(
                                ui,
                                "MP4 (H.264 · 通用高兼容)",
                                state.export_format == "mp4",
                                vec2(190.0, 34.0),
                            )
                            .clicked()
                            {
                                state.export_format = "mp4".to_owned();
                            }
                            if theme::pill_button(
                                ui,
                                "WebM (VP9 · 轻量流媒体)",
                                state.export_format == "webm",
                                vec2(190.0, 34.0),
                            )
                            .clicked()
                            {
                                state.export_format = "webm".to_owned();
                            }
                        });

                        ui.add_space(16.0);
                        let can_export = !proj.clips.is_empty() && ctx.export_enabled;
                        if theme::primary_button(
                            ui,
                            "工业级 FFmpeg 合成导出",
                            can_export,
                            vec2(260.0, 42.0),
                        )
                        .clicked()
                        {
                            actions.push(VideoStudioAction::ExportProject {
                                project_id: proj.id.clone(),
                                format: state.export_format.clone(),
                            });
                            state.notice = format!(
                                "已提交「{}」的 {} 导出任务…",
                                proj.name,
                                state.export_format.to_ascii_uppercase()
                            );
                        }
                        if proj.clips.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("当前工程还没有视频或图片片段，请先前往「多轨剪辑台」添加素材。")
                                    .size(theme::text::CAPTION)
                                    .color(theme::FAINT),
                            );
                        }

                        if ctx.export_status.is_some() || ctx.export_progress.is_some() {
                            ui.add_space(14.0);
                            draw_progress_card(
                                ui,
                                "FFmpeg 合成导出进度",
                                ctx.export_status.unwrap_or("正在合成导出…"),
                                ctx.export_progress,
                                theme::LAVENDER,
                            );
                        }
                    } else {
                        theme::glass_sunken().show(ui, |ui| {
                            ui.label(
                                RichText::new("尚未选择视频工程，请在右侧工程列表选择或新建工程。")
                                    .size(theme::text::BODY)
                                    .color(theme::DIM),
                            );
                        });
                    }
                });
                theme::refract_after(ui, inner.response.rect);
            },
        );

        // ── 右侧区：全部视频工程管理列表 ──
        ui.allocate_ui_with_layout(
            vec2(right_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let inner = theme::glass_card().show(ui, |ui| {
                    ui.set_min_height((total_h - 34.0).max(380.0));
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("全部视频工程（{}）", ctx.projects.len()))
                                .size(theme::text::SUBTITLE)
                                .strong()
                                .color(theme::INK),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::pill_button(ui, "刷新", false, vec2(52.0, 24.0)).clicked() {
                                actions.push(VideoStudioAction::RefreshProjects);
                            }
                        });
                    });
                    ui.add_space(8.0);

                    let list_h = (total_h - 90.0).max(240.0);
                    egui::ScrollArea::vertical()
                        .id_salt("export_hub_projects_scroll")
                        .max_height(list_h)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if ctx.projects.is_empty() {
                                ui.label(
                                    RichText::new("暂无已保存的视频工程")
                                        .size(theme::text::CAPTION)
                                        .color(theme::FAINT),
                                );
                                return;
                            }
                            for proj in ctx.projects {
                                let is_cur = current_project.is_some_and(|c| c.id == proj.id);
                                theme::glass_sunken()
                                    .stroke(Stroke::new(
                                        1.0,
                                        if is_cur { theme::ACCENT } else { theme::EDGE },
                                    ))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    RichText::new(truncate_chars(&proj.name, 16))
                                                        .size(theme::text::BODY)
                                                        .strong()
                                                        .color(theme::INK),
                                                );
                                                ui.label(
                                                    RichText::new(format!(
                                                        "{}×{} · {} 段 · {}",
                                                        proj.canvas_width,
                                                        proj.canvas_height,
                                                        proj.clips.len(),
                                                        format_timecode(project_total_duration_ms(proj))
                                                    ))
                                                    .size(10.5)
                                                    .color(theme::FAINT),
                                                );
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("删除")
                                                                    .size(10.5)
                                                                    .color(theme::ERR),
                                                            )
                                                            .frame(false),
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.push(VideoStudioAction::DeleteProject {
                                                            id: proj.id.clone(),
                                                        });
                                                    }
                                                    if !is_cur
                                                        && theme::pill_button(
                                                            ui,
                                                            "打开",
                                                            false,
                                                            vec2(48.0, 24.0),
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.push(VideoStudioAction::SelectProject {
                                                            id: proj.id.clone(),
                                                        });
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(6.0);
                            }
                        });
                });
                theme::refract_after(ui, inner.response.rect);
            },
        );
    });
}

// ─────────────────────────────── 公共小组件与工具函数 ───────────────────────────────

fn draw_metric_chip(ui: &mut egui::Ui, label: &str, value: &str, tone: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(106.0, 48.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), Color32::from_rgba_unmultiplied(24, 26, 56, 200));
    painter.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.0, theme::EDGE), StrokeKind::Inside);
    painter.text(
        rect.left_top() + vec2(10.0, 8.0),
        egui::Align2::LEFT_TOP,
        label,
        FontId::proportional(10.0),
        theme::FAINT,
    );
    painter.text(
        rect.left_bottom() + vec2(10.0, -8.0),
        egui::Align2::LEFT_BOTTOM,
        value,
        FontId::proportional(13.0),
        tone,
    );
}

fn draw_progress_card(
    ui: &mut egui::Ui,
    title: &str,
    status: &str,
    progress: Option<u8>,
    accent: Color32,
) {
    theme::glass_sunken().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(11.5).strong().color(theme::INK));
            if let Some(pct) = progress {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{}%", pct.min(100)))
                            .size(11.5)
                            .monospace()
                            .color(accent),
                    );
                });
            }
        });
        ui.add_space(4.0);
        ui.label(RichText::new(status).size(11.0).color(theme::DIM));
        if let Some(pct) = progress {
            ui.add_space(6.0);
            let bar_w = ui.available_width();
            let (bar_rect, _) = ui.allocate_exact_size(vec2(bar_w, 8.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(
                bar_rect,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(36, 38, 72, 220),
            );
            let frac = (pct.min(100) as f32) / 100.0;
            let fill_rect = Rect::from_min_size(bar_rect.min, vec2(bar_rect.width() * frac, 8.0));
            painter.rect_filled(fill_rect, CornerRadius::same(4), accent);
        }
    });
}

fn choose_ruler_step_ms(span_ms: u64) -> u64 {
    if span_ms <= 12_000 {
        1_000
    } else if span_ms <= 30_000 {
        2_000
    } else if span_ms <= 90_000 {
        5_000
    } else if span_ms <= 240_000 {
        10_000
    } else {
        30_000
    }
}

fn aspect_to_dims(idx: usize) -> (u32, u32) {
    match idx {
        1 => (720, 1280),
        2 => (1024, 1024),
        _ => (1280, 720),
    }
}

fn clip_kind_label(kind: &str) -> &'static str {
    match kind {
        "image" => "静态图片段",
        "html_anim" => "代码动画片段",
        _ => "视频片段",
    }
}

fn parse_hex_color(hex: &str) -> Option<Color32> {
    let raw = hex.trim().trim_start_matches('#');
    if raw.len() == 6 {
        let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
        let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
        let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
        Some(Color32::from_rgb(r, g, b))
    } else {
        None
    }
}

fn toggle_chip(prompt: &mut String, chip: &str) {
    if prompt.contains(chip) {
        let parts: Vec<&str> = prompt
            .split(['，', ',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != chip)
            .collect();
        *prompt = parts.join("，");
    } else if prompt.trim().is_empty() {
        *prompt = chip.to_owned();
    } else {
        let trimmed = prompt.trim_end_matches(['，', ',', ' ']);
        *prompt = format!("{trimmed}，{chip}");
    }
}

fn wave_hash(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x & 0x00ff_ffff) as f32 / 16_777_215.0
}

fn short_id() -> String {
    uuid::Uuid::new_v4().to_string().chars().take(8).collect()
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

// ─────────────────────────────── 本地兜底 6 套月光 HTML 动画模板 ───────────────────────────────

const DEFAULT_HTML_STARTER: &str = r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><style>
html,body{margin:0;width:100%;height:100%;overflow:hidden;background:#080B1E;}
canvas{display:block;width:100%;height:100%;}
</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById('c'),x=c.getContext('2d');
function render(tMs){
  const W=c.width=window.innerWidth||1280,H=c.height=window.innerHeight||720,s=tMs/1000;
  const g=x.createRadialGradient(W/2,H/2,20,W/2,H/2,W*0.65);
  g.addColorStop(0,'#1D1B4B');g.addColorStop(1,'#060816');
  x.fillStyle=g;x.fillRect(0,0,W,H);
  x.strokeStyle='rgba(185,164,245,0.55)';x.lineWidth=2;
  x.beginPath();x.ellipse(W/2,H/2,240,86,s*0.35,0,Math.PI*2);x.stroke();
  x.fillStyle='#F4F2FF';x.textAlign='center';x.font='700 58px "Microsoft YaHei",sans-serif';
  x.fillText('月影清辉 · 创意工坊',W/2,H/2+16);
}
window.__STUDIO_SEEK__=(tMs)=>render(tMs);render(0);
</script></body></html>"#;

/// 当尚未从 Core 拉取模板时的 6 套本地兜底动画模板。
pub fn fallback_html_templates() -> Vec<HtmlTemplateView> {
    vec![
        HtmlTemplateView {
            id: "moonlight-starlight-intro".to_owned(),
            name: "月影星芒片头".to_owned(),
            category: "片头".to_owned(),
            description: "旋转银紫星环与发光主标题开场动画".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: DEFAULT_HTML_STARTER.to_owned(),
        },
        HtmlTemplateView {
            id: "glass-lower-third".to_owned(),
            name: "琉璃质感下三分之一条".to_owned(),
            category: "字幕条".to_owned(),
            description: "液态玻璃人物名牌与高亮扫描流光".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 3500,
            html: DEFAULT_HTML_STARTER.replace("月影清辉 · 创意工坊", "月影清辉 · 视觉总监"),
        },
        HtmlTemplateView {
            id: "kinetic-quote-card".to_owned(),
            name: "动感金句卡片".to_owned(),
            category: "文字动画".to_owned(),
            description: "逐字弹入与呼吸光晕的短片金句卡".to_owned(),
            width: 1080,
            height: 1920,
            fps: 30,
            duration_ms: 4000,
            html: DEFAULT_HTML_STARTER.replace("月影清辉 · 创意工坊", "月光落入画面"),
        },
        HtmlTemplateView {
            id: "cyber-hud-data".to_owned(),
            name: "星环仪表数据展示".to_owned(),
            category: "数据动效".to_owned(),
            description: "发光刻度环与实时计数动效".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4500,
            html: DEFAULT_HTML_STARTER.replace("月影清辉 · 创意工坊", "STUDIO ENGINE 4K"),
        },
        HtmlTemplateView {
            id: "chapter-transition-card".to_owned(),
            name: "电影章节转场卡".to_owned(),
            category: "转场".to_owned(),
            description: "宽银幕极简章节编号与分割光丝".to_owned(),
            width: 1920,
            height: 1080,
            fps: 30,
            duration_ms: 3000,
            html: DEFAULT_HTML_STARTER.replace("月影清辉 · 创意工坊", "CHAPTER 01 · 月下书房"),
        },
        HtmlTemplateView {
            id: "ending-credit-roll".to_owned(),
            name: "星夜片尾谢幕卡".to_owned(),
            category: "片尾".to_owned(),
            description: "温柔星尘淡出与订阅引导收尾".to_owned(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: DEFAULT_HTML_STARTER.replace("月影清辉 · 创意工坊", "感谢观看 · 下期再见"),
        },
    ]
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_clip(id: &str, in_ms: u64, out_ms: u64, speed: f32) -> VideoClipView {
        VideoClipView {
            id: id.to_owned(),
            media_id: format!("media-{id}"),
            name: format!("镜头 {id}"),
            kind: "video".to_owned(),
            source_duration_ms: out_ms,
            in_ms,
            out_ms,
            speed,
            volume: 1.0,
            preset: "moonlight".to_owned(),
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            blur: 0.0,
            vignette: 0.2,
            sharpen: 0.0,
            flip_h: false,
            flip_v: false,
            transition_kind: "none".to_owned(),
            transition_ms: 500,
            ken_burns: "none".to_owned(),
        }
    }

    #[test]
    fn format_timecode_formats_minutes_seconds_centiseconds() {
        assert_eq!(format_timecode(0), "00:00.00");
        assert_eq!(format_timecode(1_250), "00:01.25");
        assert_eq!(format_timecode(65_430), "01:05.43");
        assert_eq!(format_timecode(600_000), "10:00.00");
    }

    #[test]
    fn timeline_duration_and_clip_at_playhead_respect_speed() {
        let project = VideoProjectView {
            id: "proj-1".to_owned(),
            name: "测试工程".to_owned(),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
            zoom: 60.0,
            canvas_width: 1280,
            canvas_height: 720,
            canvas_fps: 30,
            clips: vec![
                // 4000ms @ 2.0x = 2000ms
                sample_clip("c1", 0, 4000, 2.0),
                // 3000ms @ 1.0x = 3000ms
                sample_clip("c2", 1000, 4000, 1.0),
            ],
            overlays: vec![OverlayView {
                id: "ov-1".to_owned(),
                text: "片头".to_owned(),
                start_ms: 0,
                end_ms: 6200,
                x_ratio: 0.5,
                y_ratio: 0.84,
                font_size: 44,
                color: "#F4F2FF".to_owned(),
                style: "subtitle".to_owned(),
            }],
            audio_clips: Vec::new(),
        };

        // V1 总长 5000ms，但 T1 花字延至 6200ms，工程总时长应取 6200ms
        assert_eq!(project_total_duration_ms(&project), 6200);

        // 1000ms 落在片段 c1 中段，因 2.0x 倍速对应源时间 2000ms
        let (idx1, clip1, src1) = clip_at_playhead(&project, 1000).expect("应当命中 c1");
        assert_eq!(idx1, 0);
        assert_eq!(clip1.id, "c1");
        assert_eq!(src1, 2000);

        // 2500ms 落在片段 c2 起点后 500ms，加上 in_ms=1000 对应源时间 1500ms
        let (idx2, clip2, src2) = clip_at_playhead(&project, 2500).expect("应当命中 c2");
        assert_eq!(idx2, 1);
        assert_eq!(clip2.id, "c2");
        assert_eq!(src2, 1500);
    }

    #[test]
    fn compute_v1_layout_subtracts_transition_overlap_consistently_with_backend() {
        let c1 = sample_clip("c1", 0, 3750, 1.0);
        let mut c2 = sample_clip("c2", 0, 3750, 1.0);
        c2.transition_kind = "dissolve".to_owned();
        c2.transition_ms = 1000;

        let (spans, total_ms) = compute_v1_layout(&[c1, c2], 30);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].start_ms, 0);
        assert_eq!(spans[0].end_ms, 3750);
        assert_eq!(spans[1].transition_overlap_ms, 1000);
        assert_eq!(spans[1].start_ms, 2750);
        assert_eq!(spans[1].end_ms, 6500);
        assert_eq!(total_ms, 6500);
    }

    #[test]
    fn build_edit_json_matches_core_contract() {
        let mut eff = VideoEffect::default();
        eff.preset = VideoFilterPreset::Moonlight;
        eff.vignette = 0.4;
        eff.flip_h = true;

        let edit_eff = build_edit_set_effects("clip-a", &eff);
        assert_eq!(edit_eff["operation"], "set_effects");
        assert_eq!(edit_eff["clipId"], "clip-a");
        assert_eq!(edit_eff["effects"]["preset"], "moonlight");
        assert_eq!(edit_eff["effects"]["flipH"], true);

        let edit_tr = build_edit_set_transition("clip-a", VideoTransitionKind::WipeLeft, 650);
        assert_eq!(edit_tr["operation"], "set_transition");
        assert_eq!(edit_tr["transition"]["kind"], "wipe-left");
        assert_eq!(edit_tr["transition"]["durationMs"], 650);

        let edit_kb = build_edit_set_ken_burns("clip-a", KenBurnsMotion::ZoomIn);
        assert_eq!(edit_kb["operation"], "set_ken_burns");
        assert_eq!(edit_kb["motion"], "zoom-in");

        let edit_spec = build_edit_set_canvas_spec(720, 1280, 30);
        assert_eq!(edit_spec["operation"], "set_canvas_spec");
        assert_eq!(edit_spec["spec"]["width"], 720);
        assert_eq!(edit_spec["spec"]["height"], 1280);
    }

    #[test]
    fn parse_projects_json_and_ai_payload_work() {
        let body = json!({
            "data": {
                "projects": [
                    {
                        "id": "p-99",
                        "name": "月夜宣传片",
                        "updatedAt": "2026-12-03T01:00:00Z",
                        "zoom": 60.0,
                        "canvas": { "width": 1080, "height": 1920, "fps": 30 },
                        "clips": [
                            {
                                "id": "c-1",
                                "mediaId": "m-1",
                                "name": "镜头一",
                                "kind": "image",
                                "sourceDurationMs": 3500,
                                "inMs": 0,
                                "outMs": 3500,
                                "kenBurns": "zoom-in",
                                "transitionIn": { "kind": "dissolve", "durationMs": 600 }
                            }
                        ],
                        "overlays": [],
                        "audioClips": []
                    }
                ]
            }
        });
        let projects = parse_projects_json(&body);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].updated_at, "2026-12-03T01:00:00Z");
        assert_eq!(projects[0].canvas_width, 1080);
        assert_eq!(projects[0].clips[0].ken_burns, "zoom-in");
        assert_eq!(projects[0].clips[0].transition_kind, "dissolve");
        assert_eq!(projects[0].clips[0].transition_ms, 600);

        let hw = parse_video_hardware_json(&json!({
            "data": {
                "activeEncoder": "h264_nvenc",
                "displayName": "NVIDIA NVENC",
                "hardwareAccelerated": true
            }
        }));
        assert_eq!(hw, Some(("NVIDIA NVENC".to_owned(), true)));
        assert_eq!(fallback_director_presets().len(), 5);

        let mut state = VideoStudioState::default();
        state.ai_profile_id = "prof-1".to_owned();
        state.ai_prompt = "月光下缓缓推镜".to_owned();
        state.ai_protocol = VideoProtocol::GoogleVeo;
        let payload = build_ai_video_payload(&state, projects.first());
        assert_eq!(payload["profileId"], "prof-1");
        assert_eq!(payload["protocol"], "google-veo");
        assert_eq!(payload["attachToProjectId"], "p-99");
    }
}
