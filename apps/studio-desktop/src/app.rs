use crate::brand;
use crate::api::{
    self, ApiCall, ApiClient, ApiError, ApiReply, ComfyAction, CredentialProvider, DEFAULT_ORIGIN,
    GalleryItem, ImageEditMetadata, ImageGenerationRequest, JobReceipt, Profile, ProfileUpdate, PromptCompileRequest,
    PromptExpandRequest, PromptParseRequest,
};
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use image::AnimationDecoder;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
    process::Command,
};
use zeroize::{Zeroize, Zeroizing};

// 视觉 token 全部来自 theme（液态玻璃）：玻璃与文字成对定义，不在这里各改各的。
use crate::theme;
const BG: Color32 = Color32::from_rgb(20, 20, 54);
const PANEL: Color32 = theme::GLASS;
const PANEL_ALT: Color32 = theme::GLASS_HI;
const TEXT: Color32 = theme::INK;
const MUTED: Color32 = theme::DIM;
const FAINT: Color32 = theme::FAINT;
const ACCENT: Color32 = theme::ACCENT;
const OK: Color32 = theme::OK;
const WARN: Color32 = theme::WARN;
const ERR: Color32 = theme::ERR;
const CORE_API_TOKEN_PREFIX: &str = "studio_";
const CORE_API_TOKEN_SUFFIX_LEN: usize = 32;

fn api_origin_for_port(port: Option<&str>) -> String {
    match port.and_then(|value| value.parse::<u16>().ok()).filter(|value| *value != 0) {
        Some(port) => format!("http://127.0.0.1:{port}"),
        None => DEFAULT_ORIGIN.to_owned(),
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Home,
    Gallery,
    CloudImage,
    Canvas,
    Storyboard,
    Video,
    Midi,
    RigStudio,
    PromptWorkbench,
    ComfyUi,
    Profiles,
}

impl Section {
    const ALL: [Self; 11] = [
        Self::Home,
        Self::Gallery,
        Self::CloudImage,
        Self::Canvas,
        Self::Storyboard,
        Self::Video,
        Self::Midi,
        Self::RigStudio,
        Self::PromptWorkbench,
        Self::ComfyUi,
        Self::Profiles,
    ];

    /// 从 slug 还原一个 Section —— 给 `CREATIVE_STUDIO_SECTION` 用。
    fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "home" | "创作首页" => Some(Self::Home),
            "gallery" | "作品图库" => Some(Self::Gallery),
            "cloud" | "cloud-image" | "云端生图" => Some(Self::CloudImage),
            "canvas" | "design" | "board" | "设计画板" | "可画" => Some(Self::Canvas),
            "storyboard" | "director" | "分镜" | "导演分镜" => Some(Self::Storyboard),
            "video" | "视频剪辑" | "视频工坊" => Some(Self::Video),
            "midi" | "music" | "audio" | "编曲" | "编曲工坊" => Some(Self::Midi),
            "rig" | "rig-studio" | "live2d" | "soulrig" | "灵动工坊" => Some(Self::RigStudio),
            "prompt" | "prompt-workbench" | "提示词工坊" => Some(Self::PromptWorkbench),
            "comfyui" | "comfy" | "本地丹房" => Some(Self::ComfyUi),
            "profiles" | "channels" | "渠道设置" => Some(Self::Profiles),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Home => "创作首页",
            Self::Gallery => "作品图库",
            Self::CloudImage => "云端生图",
            Self::Canvas => "设计画板",
            Self::Storyboard => "导演分镜",
            Self::Video => "视频工坊",
            Self::Midi => "编曲工坊",
            Self::RigStudio => "灵动工坊",
            Self::PromptWorkbench => "提示词工坊",
            Self::ComfyUi => "本地丹房",
            Self::Profiles => "渠道设置",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Home => "最近作品与全能创作入口",
            Self::Gallery => "3D 星环展厅、检索与收藏",
            Self::CloudImage => "生成图片、参考图编辑与分屏对比",
            Self::Canvas => "可画式无限排版、模板海报与分镜故事板",
            Self::Storyboard => "剧本智能拆镜、素材绑定与一键装配成片",
            Self::Video => "多轨剪辑、画中画、配音字幕、AI 视频与 HTML 动画",
            Self::Midi => "多轨 MIDI 钢琴卷帘、内置合成器与原创配乐直通视频",
            Self::RigStudio => "纯 Rust Live2D 自动绑定、60fps OpenGL 舞台与热加载插件",
            Self::PromptWorkbench => "整理、解析并编译提示词",
            Self::ComfyUi => "检查本地引擎与模型状态",
            Self::Profiles => "渠道地址、模型能力与凭据",
        }
    }

    /// 与 `theme::glyph` 及 `theme::ENTRY_TINTS`（0..=10）严格一一对应的图标索引，
    /// 供左侧导航栏与首页 Quick Links 共用，彻底避免图标张冠李戴。
    const fn icon_index(self) -> usize {
        match self {
            Self::Home => 0,
            Self::Gallery => 1,
            Self::CloudImage => 2,
            Self::Canvas => 3,
            Self::Storyboard => 4,
            Self::Video => 5,
            Self::Midi => 6,
            Self::PromptWorkbench => 7,
            Self::ComfyUi => 8,
            Self::Profiles => 9,
            Self::RigStudio => 10,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComfyWorkflowChoice {
    CoreSelected,
    BuiltinDanfang,
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageMode {
    Generate,
    Edit,
}

#[derive(Clone)]
struct ResultView {
    tone: Color32,
    status: String,
    body: Option<Value>,
}

struct WorkItem {
    section: Section,
    label: String,
    origin: String,
    call: ApiCall,
}

struct WorkResult {
    section: Section,
    label: String,
    result: Result<ApiReply, ApiError>,
}

struct JobProgress {
    state: String,
    next_poll: Option<Instant>,
    poll_in_flight: bool,
}

/// 丹房参数面板的本地状态。
///
/// 刻意全部用具体类型而不是 Option：界面上「不填」用默认值表达更自然，
/// 真正要不要透传由 submit 时决定（只把跟默认值不同的字段发出去）。
struct DanfangForm {
    mode: String,
    negative: String,
    ckpt: String,
    width: u32,
    height: u32,
    steps: u32,
    cfg: f32,
    sampler: String,
    scheduler: String,
    seed: i64,
    batch: u32,
    ipa_on: bool,
    ipa_weight: f32,
    /// 重绘幅度（仅图生图）：1.0 = 完全重画，0.3 = 只改一点点。
    denoise: f32,
    /// 图生图的底图（ComfyUI input 目录里的文件名）。
    init_image: String,
    /// IPAdapter 的参考图（ComfyUI input 目录里的文件名）。
    ipa_ref: String,
    prefix: String,
    ckpt_options: Vec<String>,
    sampler_options: Vec<String>,
    scheduler_options: Vec<String>,
}

impl Default for DanfangForm {
    fn default() -> Self {
        // 与 Core 侧 DanfangParams::default() 保持一致，这样"没改过"就等于不改
        Self {
            mode: "txt2img".to_owned(),
            negative: String::new(),
            ckpt: String::new(),
            width: 896,
            height: 1152,
            steps: 32,
            cfg: 6.0,
            sampler: "dpmpp_2m".to_owned(),
            scheduler: "karras".to_owned(),
            seed: -1,
            batch: 1,
            ipa_on: false,
            ipa_weight: 0.35,
            denoise: 1.0,
            init_image: String::new(),
            ipa_ref: String::new(),
            prefix: "yq-panel".to_owned(),
            ckpt_options: Vec::new(),
            sampler_options: Vec::new(),
            scheduler_options: Vec::new(),
        }
    }
}

struct GalleryEntry {
    item: GalleryItem,
    /// 网格用的小图（320px 边长）。便宜，适合铺一屏。
    texture: Option<egui::TextureHandle>,
    thumbnail_loading: bool,
    /// 预览用的原图纹理。缩略图放大到整屏会糊，所以大图单独取一次并缓存；
    /// 同一张只取一次，切来切去不会反复冷加载。
    preview: Option<egui::TextureHandle>,
    preview_loading: bool,
}

struct GeneratedAsset {
    job_id: String,
    asset_id: String,
    media_type: String,
    file_name: String,
    temp_path: PathBuf,
    byte_len: usize,
    is_gif: bool,
    texture: Option<egui::TextureHandle>,
}

struct GifPlayer {
    frames: Vec<(egui::TextureHandle, Duration)>,
    current: usize,
    next_advance: Instant,
    playing: bool,
}

struct VolatileCredentialStore(Mutex<Zeroizing<String>>);

#[cfg(windows)]
fn windows_studio_token(account: &str) -> Option<Zeroizing<String>> {
    keyring::Entry::new("dsh-creative-studio", account)
        .ok()?
        .get_password()
        .ok()
        .map(Zeroizing::new)
}

#[cfg(not(windows))]
fn windows_studio_token(_account: &str) -> Option<Zeroizing<String>> {
    None
}

impl VolatileCredentialStore {
    fn new() -> Self {
        Self(Mutex::new(Zeroizing::new(String::new())))
    }

    fn set(&self, token: &str) {
        if let Ok(mut stored) = self.0.lock() {
            *stored = Zeroizing::new(token.to_owned());
        }
    }
}

impl CredentialProvider for VolatileCredentialStore {
    fn pairing_token(&self) -> Option<Zeroizing<String>> {
        let manual = self.0.lock().ok()
            .map(|stored| Zeroizing::new(stored.to_string()))
            .filter(|token| !token.trim().is_empty());
        manual.or_else(|| windows_studio_token("core-admin-token"))
    }
}

pub struct StudioApp {
    selected: Section,
    api_origin: String,
    /// 是否已经为「连不上 Core」自动拉起过一次。
    /// 只试一次：连不上→拉起→还连不上→再拉起 会把机器拖死，也掩盖真因。
    auto_spawn_attempted: bool,
    /// 自动拉起 Core 之后，下一次该去复查 health 的时刻。
    ///
    /// 为什么需要它：拉起成功只说明「进程起来了」，不等于「服务已经在监听」。
    /// 踩过：拉起后只报了一次「已尝试启动」，之后再没复查，于是界面一直停在未连接 ——
    /// 而实际上 Core 已经跑起来了（pid 在、端口在听）。**拉了不复查，等于没拉。**
    core_recheck_at: Option<std::time::Instant>,
    /// 还剩几次复查机会。
    ///
    /// 只复查一次是不够的：实测 Core 从「进程起来」到「能应答」有时超过 3 秒，
    /// 一次失败就放弃，界面会永远停在未连接 —— 而 Core 明明已经在跑。
    /// 6 次 × 2 秒 = 最多等 12 秒，够了；再多就是掩盖真正的问题。
    core_recheck_left: u8,
    /// Core 是否真的应答过（health 成功过）。
    ///
    /// ★ 为什么不能靠 `core_tone != ERR` 判断：WARN 也 `!= ERR`。
    ///   踩过——复查代码写成「不是 ERR 就当连上了」，而拉起后状态正是 WARN，
    ///   于是第一次复查就自己清掉了，一次 health 都没发出去，界面永远停在未连接。
    ///   **用颜色表达状态，再拿颜色反推状态，就是这个下场。**
    core_connected: bool,
    /// 顶栏 logo 的纹理句柄。懒加载一次，之后每帧复用。
    brand_logo: Option<egui::TextureHandle>,
    /// 首页空态背景。同上，只在还没有作品时用到。
    brand_hero: Option<egui::TextureHandle>,
    /// Moonlight 全局背景壁纸、名片圆形头像与空态发光星蝶纹理。
    moon_hero_tex: Option<egui::TextureHandle>,
    moon_avatar_tex: Option<egui::TextureHandle>,
    moon_empty_tex: Option<egui::TextureHandle>,
    /// Core 从「没连上」变成「就绪」的那一刻要不要补拉首屏数据。
    ///
    /// 踩过：`refresh_all` 在启动时一口气发出 7 个请求，而那时 Core 可能还没起来 ——
    /// 于是首屏永远是「暂时无法读取最近作品」，顶部却显示绿色「Core 已就绪」。
    /// 用户看到的是两个互相矛盾的状态，只能自己去点刷新。
    /// 这里在连上的那一刻**自动补一次**，省掉那一下。
    pending_first_paint: bool,
    pairing_token: String,
    pairing_feedback: Option<&'static str>,
    credentials: Arc<VolatileCredentialStore>,
    provider_credential: String,
    /// 渠道保存成功后自动续写服务商密钥的暂存槽：(profile_id, credential)。
    pending_credential_save: Option<(String, Zeroizing<String>)>,
    /// 刚完成渠道保存或密钥写入，下次拉回 `profiles` 时将 Core 规范化后的完整渠道回填进草稿与云端生图。
    sync_draft_on_profiles_refresh: bool,
    /// 最近一次保存的目标渠道 ID，用于在刷新列表后精准同步该渠道。
    last_saved_profile_id: Option<String>,
    work_tx: mpsc::Sender<WorkItem>,
    result_rx: mpsc::Receiver<WorkResult>,
    results: HashMap<String, ResultView>,
    core_state: String,
    core_tone: Color32,
    core_data_dir: Option<String>,
    core_version: Option<String>,
    font_status: String,
    /// 毛玻璃底板：最近作品大图模糊后的纹理，面板采样它来「透出」背景。
    backdrop: theme::Backdrop,
    /// 连接设置默认收起：Core 地址与配对码不是每次创作都要看的东西。
    show_connection: bool,
    profiles: Vec<Profile>,
    selected_profile_id: String,
    profile_draft: Profile,
    image_gen_import_json: String,
    image_gen_import_error: Option<&'static str>,
    image_gen_import_source: Option<bool>,
    new_model_id: String,
    model_sizes: HashMap<String, String>,
    model_qualities: HashMap<String, String>,
    model_formats: HashMap<String, String>,
    model_size_tables: HashMap<String, String>,
    model_extra_bodies: HashMap<String, String>,
    invalid_model_json: HashSet<String>,
    image_mode: ImageMode,
    image_model: String,
    image_prompt: String,
    image_size: String,
    image_ratio: String,
    image_tier: String,
    use_custom_size: bool,
    custom_width: u32,
    custom_height: u32,
    image_quality: String,
    image_format: String,
    gif_mode: bool,
    gif_frames: u8,
    gif_duration: u16,
    edit_files: Vec<PathBuf>,
    prompt_folder: Option<PathBuf>,
    prompt_text: String,
    prompt_show_nsfw: bool,
    compile_formats: [bool; 5],
    include_negative: bool,
    expand_nsfw: bool,
    comfy_prompt: String,
    /// 丹房参数面板。后端已支持 18 个字段透传，界面必须给入口，
    /// 否则那些能力等于没有 —— 这是"参数透传"的另一半。
    comfy_params: DanfangForm,
    /// Core 报回来的宽高吸附说明（比如 900 → 896）
    comfy_adjustments: Vec<String>,
    comfy_workflow_choice: ComfyWorkflowChoice,
    comfy_custom_workflow: String,
    comfy_prompt_id: String,
    comfy_history_in_flight: bool,
    comfy_history_next_poll: Option<Instant>,
    comfy_history_polls_left: u8,
    comfy_import_in_flight: bool,
    comfy_import_job_id: Option<String>,
    video_projects: Value,
    video_file: Option<PathBuf>,
    selected_project_id: String,
    new_project_name: String,
    clip_id: String,
    trim_start_ms: u64,
    trim_end_ms: u64,
    split_at_ms: u64,
    reorder_index: usize,
    timeline_zoom: f32,
    export_format: String,
    jobs: HashMap<String, JobProgress>,
    requested_assets: HashSet<String>,
    generated_assets: Vec<GeneratedAsset>,
    gallery_items: Vec<GalleryEntry>,
    gallery_selected: usize,
    /// 多选集合（批量下载/批量收藏用）。与 gallery_selected（右侧预览的单张）并存：
    /// 单选决定「看哪张」，多选决定「对哪些动手」。
    gallery_checked: std::collections::BTreeSet<String>,
    gallery_loading: bool,
    gallery_thumbnail_requested: HashSet<String>,
    /// 已请求过原图预览的作品 key（避免切来切去反复冷加载）
    gallery_preview_requested: HashSet<String>,
    /// 缩略图重试队列：(作品 key, 下次可重试时刻, 已试次数)
    gallery_retry: Vec<(String, Instant, u8)>,
    /// 云端生图：一次生成几张（1–4）
    image_count: u8,
    /// 图库页：搜索词
    gallery_query: String,
    /// 图库页：搜索防抖到期时刻（~220ms 静默后再发请求，避免逐字卡顿重读）
    gallery_search_due: Option<Instant>,
    /// 图库页：媒体类型筛选（空=全部）
    gallery_media: String,
    /// 图库页：只看收藏
    gallery_favorite_only: bool,
    /// 按模型/工作流精确筛选；空 = 全部。
    ///
    /// 这是「继承丹房分类」的落点：丹房生成时 workflowId 会写进作品的 model，
    /// 所以这里选一个具体模型名，就等价于「只看这一路出的图」。
    gallery_model_filter: Option<String>,
    /// 从当前已加载的列表里归纳出可选的分类（模型名 → 数量），随分页数据自动更新。
    gallery_model_facets: Vec<(String, usize)>,
    /// 灵感库：541 条内置提示词。
    /// 后端的 `inspiration_catalog` 早就能用，但前端一直没接 ——
    /// 数据做完了却没端上来，等于白做。
    inspiration_cases: Vec<InspirationCase>,
    inspiration_categories: Vec<String>,
    inspiration_query: String,
    /// 灵感库：搜索防抖到期时刻（~220ms 静默后再发请求，避免逐字重读 1.2MB JSON）
    inspiration_search_due: Option<Instant>,
    inspiration_category: Option<String>,
    inspiration_loaded: bool,
    /// 预览图的缩放与平移。
    ///
    /// 参考实现这块有「适应窗口 / 放大 / 缩小 / 全屏」，我们原来只有「按容器自适应」——
    /// 一张 1024 的图在宽屏上被缩到 500 出头，看不清细节也没法自己放大。
    /// 这两个字段就是补上「用户能自己看」这件事。
    preview_zoom: f32,
    preview_pan: egui::Vec2,
    /// 大图全屏浮层是否打开
    gallery_fullscreen: bool,
    /// 多模型对比：同一提示词同时交给多个模型，结果并列。
    ///
    /// 这是参考实现里最重的一块功能，也是「工作台」与「单发生图器」的分界 ——
    /// 单模型只能看「这张好不好」，对比才能看「哪个模型更懂这句话」。
    compare_mode: bool,
    /// 参与对比的 (profile_id, model) 组合。
    compare_targets: Vec<(String, String)>,
    /// 原生无限画布。
    ///
    /// 参考实现里画布是浏览器里的 tldraw，我们这里**自己就是源头** ——
    /// 节点在这儿摆放、拖动，然后推给 Core 的 /canvas 接口。
    canvas_doc: crate::canvas::CanvasDoc,
    canvas_view: crate::canvas::Viewport,
    /// 画布推送序号，必须单调递增（Core 靠它判断新旧）。
    canvas_sequence: u64,
    /// 画布有改动、等待推送的时刻。
    ///
    /// ★ 必须防抖：拖动一次会触发几十帧，每帧推一次等于把 Core 打满。
    ///   做法是「记下最后一次变化的时间」，静默 400ms 后再推。
    canvas_push_due: Option<Instant>,
    /// 画布节点的纹理缓存：asset_id → 纹理。
    ///
    /// 与图库的纹理分开存：同一个作品可能同时出现在两处，但它们的生命周期不同
    /// （图库翻页会清空，画布不该跟着掉图）。
    canvas_textures: std::collections::HashMap<String, egui::TextureHandle>,
    /// 已经为画布请求过缩略图的 asset_id，避免重复请求。
    canvas_texture_requested: std::collections::HashSet<String>,
    /// Core 那边对画布的摘要（模型看到的就是这几行字）。
    canvas_digest: String,
    /// 正在拉取模型列表。
    model_discovering: bool,
    /// 图库的三维视图：相机 + 是否启用。
    gallery_carousel: crate::gallery3d::Carousel,
    gallery_3d: bool,
    /// 图库详情预览与全屏灯箱切图交叉淡化 + 方向滑移转场
    gallery_detail_crossfade: crate::motion::CrossfadeImageTransition,
    gallery_lightbox_crossfade: crate::motion::CrossfadeImageTransition,
    /// 3D 星环 ↔ 平面总览丝滑星雾切场转场
    gallery_view_transition: crate::motion::ViewModeTransition,
    /// 拉回来的模型名（点一下填进「模型名称」）。
    discovered_models: Vec<String>,
    /// 图库页：下一页游标；None 表示到底
    gallery_next_cursor: Option<String>,
    /// 图库页：上一页请求使用的游标（用于「加载更多」）
    gallery_page_cursor: Option<String>,
    /// 图库页：满足条件的总条数
    gallery_total: usize,
    gallery_open_after_download: HashSet<String>,
    gallery_edit_after_download: HashSet<String>,
    gallery_save_targets: HashMap<String, PathBuf>,
    ref_thumbnails: HashMap<PathBuf, Option<egui::TextureHandle>>,
    gif_players: HashMap<String, GifPlayer>,
    confirm_delete: Option<(String, String)>,
    save_status: String,
    /// 双境过渡值（0.0 = 月下书房，1.0 = 玄青暗房），平滑插值避免切页闪变
    darkroom_blend: f32,
    /// 手动覆盖双境：None = 自动（首页月影 / 工作区暗房）
    darkroom_override: Option<bool>,
    /// 鼠标平滑 3D 视差偏移 (-1..1)
    parallax: Vec2,
    /// 3D 展厅中当前悬停的作品索引（沿法线前跃）
    gallery_3d_hover: Option<usize>,
    /// 云端生图：右侧参数抽屉开关与平滑展开比例 (0..1)
    cloud_drawer_open: bool,
    cloud_drawer_anim: f32,
    /// 云端生图：双图分屏对比拉杆（Before/After Split Slider）
    split_compare: bool,
    split_ratio: f32,
    split_secondary: Option<usize>,
    /// 云端生图：不离场侧滑「词韵星盘」灵感抽屉开关
    cloud_star_drawer: bool,
    /// 同行者实时同步：上次巡检时刻、已知最新 asset_id 与新稿轻提示
    live_sync_at: Instant,
    known_latest_asset: Option<String>,
    companion_toast: Option<(String, String, Instant)>,
    /// 独立可画式设计画板状态
    design_board: crate::design_board::DesignBoardState,
    /// 设计画板是否存在尚未落库推送的本地编辑（防止切回画板时被自动拉取覆盖）
    canvas_dirty: bool,
    /// 用户手动点击「拉取设计」时强制覆盖本地画布
    canvas_force_pull: bool,
    /// 左侧导览栏平滑滑行月光玻璃胶囊物理弹簧与目标矩形
    nav_rail_spring: crate::motion::NavRailSpring,
    nav_last_target_rect: Option<egui::Rect>,
    /// 主内容区 200ms 柔光叠化切页转场与上一帧渲染的分栏
    page_transition: crate::motion::PageTransition,
    last_rendered_section: Section,
    /// 缩略图重试次数与已达上限的失败键集合（根治无限重试死循环）
    gallery_retry_attempts: HashMap<String, u8>,
    gallery_failed_keys: HashSet<String>,
    /// 四合一月下视频工坊状态与视图数据
    video_studio: crate::video_studio::VideoStudioState,
    video_project_views: Vec<crate::video_studio::VideoProjectView>,
    html_templates: Vec<crate::video_studio::HtmlTemplateView>,
    video_monitor_tex: Option<egui::TextureHandle>,
    video_preview: crate::video_preview::VideoPreviewEngine,
    video_hw_label: Option<String>,
    video_hw_accelerated: bool,
    director_presets: Vec<crate::video_studio::DirectorPresetView>,
    video_export_enabled: bool,
    video_ffmpeg_available: Option<bool>,
    video_export_job_id: Option<String>,
    video_ai_job_id: Option<String>,
    video_html_job_id: Option<String>,
    video_pending_audio_project: Option<String>,
    video_status_banner: String,
    /// 原生零依赖实时音频引擎（服务 MIDI 钢琴卷帘与视频工坊有声预览）
    audio_engine: crate::audio_engine::NativeAudioEngine,
    /// 月光钢琴卷帘 MIDI 编曲工坊状态与工程视图
    midi_studio: crate::midi_studio::MidiStudioState,
    midi_projects: Vec<crate::midi_studio::MidiProjectView>,
    midi_templates: Vec<crate::midi_studio::MidiTemplateView>,
    selected_midi_project_id: String,
    midi_rendering: bool,
    midi_pending_play: Option<(String, u64, Option<(u64, u64)>)>,
    midi_cached_audio_fingerprint: Option<String>,
    midi_status_banner: String,
    midi_beat_markers_by_video: HashMap<String, Vec<u64>>,
    /// Wave 2：渠道连通性实时探测结果 (reachable, http_status, latency_ms, detail)
    channel_test_result: Option<(bool, Option<u16>, u64, String)>,
    channel_testing: bool,
    /// Wave 2：3D 展厅聚焦态 2.2x 圆形放大镜开关
    gallery_3d_magnifier: bool,
    /// Wave 2：局部涂抹重绘蒙版浮窗状态与底图纹理
    inpaint_mask: crate::inpaint_mask::InpaintMaskState,
    inpaint_source_tex: Option<egui::TextureHandle>,
    inpaint_pending_gallery_key: Option<(String, String)>,
    /// Wave 2：设计画板「送入视频」异步串联目标视频工程 ID
    design_board_send_to_video: bool,
    /// Wave 3：视频工坊 A1 音轨实时有声监听状态与 V2 画中画贴图缓存
    video_audio_loaded_media_id: Option<String>,
    video_audio_loading_media_id: Option<String>,
    video_audio_was_playing: bool,
    video_srt_export_target: Option<PathBuf>,
    video_pip_textures: HashMap<String, egui::TextureHandle>,
    /// Wave 4：导演分镜流水线状态
    storyboard_studio: crate::storyboard_studio::StoryboardStudioState,
    /// Wave 4：可折叠右侧「Agent 共创实况舱」抽屉状态与轮询节拍
    agent_drawer: crate::agent_drawer::AgentDrawerState,
    agent_activity_last_poll: Instant,
    /// 第 11 工作台：灵动工坊（SoulRig Studio）实时 OpenGL 舞台与热加载插件状态
    rig_studio: crate::rig_studio::RigStudioState,
}

impl StudioApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let font_status = load_system_cjk_fonts(&cc.egui_ctx);
        apply_theme(&cc.egui_ctx);
        let credentials = Arc::new(VolatileCredentialStore::new());
        let worker_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let (work_tx, work_rx) = mpsc::channel::<WorkItem>();
        let (result_tx, result_rx) = mpsc::channel::<WorkResult>();
        // ★ 1 个 worker。曾经开过 4 个想加速缩略图，结果是：
        // Core 侧缩略图信号量只有 2，超出的立刻拿到 503 busy，
        // 而客户端当时不重试 —— 网格里就只有一两张图能出来。
        // 现在并发靠 Core 内部（2 槽）+ 客户端失败重试，接收端保持单点。
        let work_rx = Arc::new(Mutex::new(work_rx));
        for index in 0..1 {
            let work_rx = work_rx.clone();
            let result_tx = result_tx.clone();
            let worker_credentials = worker_credentials.clone();
            thread::Builder::new()
                .name(format!("studio-api-worker-{index}"))
                .spawn(move || loop {
                    // 这里刻意只有一个接收点：std 的 mpsc Receiver 不能克隆，
                    // 想多线程消费就得持锁 —— 而持锁等方法等于把并发又串回去。
                    // 所以接收端由一把锁串起来，真正的并发在 Core 侧（缩略图 2 槽）。
                    let work = {
                        let receiver = match work_rx.lock() {
                            Ok(receiver) => receiver,
                            Err(_) => return,
                        };
                        receiver.recv()
                    };
                    let Ok(work) = work else { return };
                    let result = ApiClient::new(&work.origin, worker_credentials.clone())
                        .and_then(|client| client.execute(work.call));
                    let _ = result_tx.send(WorkResult {
                        section: work.section,
                        label: work.label,
                        result,
                    });
                })
                .expect("API worker thread must start");
        }
        let initial_section = std::env::var("CREATIVE_STUDIO_SECTION")
            .ok()
            .and_then(|slug| Section::from_slug(&slug))
            .unwrap_or(Section::Home);
        let preview_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let rig_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let has_gl = cc.gl.is_some();
        let mut app = Self {
            // 允许从环境变量指定打开的页：`CREATIVE_STUDIO_SECTION=profiles`。
            // 写错了就当没写，回首页 —— 一个错的环境变量不该让程序起不来。
            selected: initial_section,
            auto_spawn_attempted: false,
            core_recheck_at: None,
            core_recheck_left: 0,
            core_connected: false,
            brand_logo: None,
            brand_hero: None,
            moon_hero_tex: None,
            moon_avatar_tex: None,
            moon_empty_tex: None,
            pending_first_paint: false,
            api_origin: api_origin_for_port(std::env::var("CREATIVE_STUDIO_PORT").ok().as_deref()),
            pairing_token: String::new(),
            pairing_feedback: None,
            credentials,
            provider_credential: String::new(),
            pending_credential_save: None,
            sync_draft_on_profiles_refresh: false,
            last_saved_profile_id: None,
            work_tx,
            result_rx,
            results: HashMap::new(),
            core_state: "正在检查 Core 连接".to_owned(),
            core_tone: WARN,
            core_data_dir: None,
            core_version: None,
            font_status,
            backdrop: theme::Backdrop::default(),
            show_connection: false,
            profiles: Vec::new(),
            selected_profile_id: String::new(),
            profile_draft: Profile {
                id: "default".to_owned(),
                label: "默认渠道".to_owned(),
                provider: "openai-compat".to_owned(),
                ..Profile::default()
            },
            image_gen_import_json: String::new(),
            image_gen_import_error: None,
            image_gen_import_source: None,
            new_model_id: String::new(),
            model_sizes: HashMap::new(),
            model_qualities: HashMap::new(),
            model_formats: HashMap::new(),
            model_size_tables: HashMap::new(),
            model_extra_bodies: HashMap::new(),
            invalid_model_json: HashSet::new(),
            image_mode: ImageMode::Generate,
            image_model: String::new(),
            image_prompt: String::new(),
            image_size: String::new(),
            image_ratio: String::new(),
            image_tier: String::new(),
            use_custom_size: false,
            custom_width: 1024,
            custom_height: 1024,
            image_quality: String::new(),
            image_format: String::new(),
            gif_mode: false,
            gif_frames: 9,
            gif_duration: 200,
            edit_files: Vec::new(),
            prompt_folder: None,
            prompt_text: String::new(),
            prompt_show_nsfw: false,
            compile_formats: [true, true, true, true, true],
            include_negative: true,
            expand_nsfw: false,
            comfy_prompt: String::new(),
            comfy_params: DanfangForm::default(),
            comfy_adjustments: Vec::new(),
            comfy_workflow_choice: ComfyWorkflowChoice::CoreSelected,
            comfy_custom_workflow: String::new(),
            comfy_prompt_id: String::new(),
            comfy_history_in_flight: false,
            comfy_history_next_poll: None,
            comfy_history_polls_left: 0,
            comfy_import_in_flight: false,
            comfy_import_job_id: None,
            video_projects: Value::Null,
            video_file: None,
            selected_project_id: String::new(),
            new_project_name: String::new(),
            clip_id: String::new(),
            trim_start_ms: 0,
            trim_end_ms: 5000,
            split_at_ms: 2500,
            reorder_index: 0,
            timeline_zoom: 1.0,
            export_format: "mp4".to_owned(),
            jobs: HashMap::new(),
            requested_assets: HashSet::new(),
            generated_assets: Vec::new(),
            gallery_items: Vec::new(),
            gallery_selected: 0,
        gallery_checked: Default::default(),
            gallery_loading: false,
            gallery_thumbnail_requested: HashSet::new(),
            gallery_preview_requested: HashSet::new(),
            gallery_retry: Vec::new(),
            gallery_query: String::new(),
            gallery_search_due: None,
            gallery_media: String::new(),
            gallery_favorite_only: false,
        gallery_model_filter: None,
        gallery_model_facets: Vec::new(),
        inspiration_cases: Vec::new(),
        inspiration_categories: Vec::new(),
        inspiration_query: String::new(),
        inspiration_search_due: None,
        inspiration_category: None,
        inspiration_loaded: false,
        preview_zoom: 1.0,
        preview_pan: egui::Vec2::ZERO,
        gallery_fullscreen: false,
        compare_mode: false,
        compare_targets: Vec::new(),
        canvas_doc: crate::canvas::CanvasDoc::default(),
        canvas_view: crate::canvas::Viewport::default(),
        canvas_sequence: 0,
        canvas_push_due: None,
        canvas_textures: Default::default(),
        canvas_texture_requested: Default::default(),
        canvas_digest: String::new(),
        model_discovering: false,
        // CREATIVE_STUDIO_GALLERY_3D=1/helix/wall 时直接进三维；=2 聚焦第 0 张。
        gallery_carousel: {
            let mut carousel = crate::gallery3d::Carousel::default();
            if let Ok(mode) = std::env::var("CREATIVE_STUDIO_GALLERY_3D") {
                match mode.trim().to_ascii_lowercase().as_str() {
                    "2" => {
                        carousel.focus_on(0);
                        carousel.zoom = 1.0;
                    }
                    "helix" => carousel.formation = crate::gallery3d::Formation::Helix,
                    "wall" => carousel.formation = crate::gallery3d::Formation::Wall,
                    _ => {}
                }
            }
            carousel
        },
        gallery_3d: std::env::var("CREATIVE_STUDIO_GALLERY_3D").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "2" | "helix" | "wall")
        }),
        gallery_detail_crossfade: crate::motion::CrossfadeImageTransition::new(),
        gallery_lightbox_crossfade: crate::motion::CrossfadeImageTransition::new(),
        gallery_view_transition: crate::motion::ViewModeTransition::new(),
        discovered_models: Vec::new(),
            image_count: 1,
            gallery_next_cursor: None,
            gallery_page_cursor: None,
            gallery_total: 0,
            gallery_open_after_download: HashSet::new(),
            gallery_edit_after_download: HashSet::new(),
            gallery_save_targets: HashMap::new(),
            ref_thumbnails: HashMap::new(),
            gif_players: HashMap::new(),
            confirm_delete: None,
            save_status: String::new(),
            darkroom_blend: 0.0,
            darkroom_override: None,
            parallax: Vec2::ZERO,
            gallery_3d_hover: None,
            cloud_drawer_open: true,
            cloud_drawer_anim: 1.0,
            split_compare: std::env::var("CREATIVE_STUDIO_CLOUD_SPLIT").is_ok_and(|v| v == "1"),
            split_ratio: 0.5,
            split_secondary: None,
            cloud_star_drawer: std::env::var("CREATIVE_STUDIO_STAR_DRAWER").is_ok_and(|v| v == "1"),
            live_sync_at: Instant::now(),
            known_latest_asset: None,
            companion_toast: None,
            design_board: crate::design_board::DesignBoardState::default(),
            canvas_dirty: false,
            canvas_force_pull: false,
            nav_rail_spring: crate::motion::NavRailSpring::new(),
            nav_last_target_rect: None,
            page_transition: crate::motion::PageTransition::new(),
            last_rendered_section: initial_section,
            gallery_retry_attempts: HashMap::new(),
            gallery_failed_keys: HashSet::new(),
            video_studio: {
                let mut vs = crate::video_studio::VideoStudioState::default();
                if let Ok(tab) = std::env::var("CREATIVE_STUDIO_VIDEO_TAB") {
                    vs.active_tab = match tab.trim().to_ascii_lowercase().as_str() {
                        "ai" | "aivideo" => crate::video_studio::VideoSubTab::AiVideo,
                        "html" | "motion" => crate::video_studio::VideoSubTab::HtmlMotion,
                        "export" => crate::video_studio::VideoSubTab::ExportHub,
                        _ => crate::video_studio::VideoSubTab::Timeline,
                    };
                }
                vs
            },
            video_project_views: Vec::new(),
            html_templates: crate::video_studio::fallback_html_templates(),
            video_monitor_tex: None,
            video_preview: crate::video_preview::VideoPreviewEngine::new(preview_credentials),
            video_hw_label: None,
            video_hw_accelerated: false,
            director_presets: crate::video_studio::fallback_director_presets(),
            video_export_enabled: false,
            video_ffmpeg_available: None,
            video_export_job_id: None,
            video_ai_job_id: None,
            video_html_job_id: None,
            video_pending_audio_project: None,
            video_status_banner: String::new(),
            audio_engine: crate::audio_engine::NativeAudioEngine::new(),
            midi_studio: crate::midi_studio::MidiStudioState::default(),
            midi_projects: Vec::new(),
            midi_templates: crate::midi_studio::fallback_midi_templates(),
            selected_midi_project_id: String::new(),
            midi_rendering: false,
            midi_pending_play: None,
            midi_cached_audio_fingerprint: None,
            midi_status_banner: String::new(),
            midi_beat_markers_by_video: HashMap::new(),
            channel_test_result: None,
            channel_testing: false,
            gallery_3d_magnifier: false,
            inpaint_mask: crate::inpaint_mask::InpaintMaskState::default(),
            inpaint_source_tex: None,
            inpaint_pending_gallery_key: None,
            design_board_send_to_video: false,
            video_audio_loaded_media_id: None,
            video_audio_loading_media_id: None,
            video_audio_was_playing: false,
            video_srt_export_target: None,
            video_pip_textures: HashMap::new(),
            storyboard_studio: crate::storyboard_studio::StoryboardStudioState::default(),
            agent_drawer: {
                let mut d = crate::agent_drawer::AgentDrawerState::default();
                if std::env::var("CREATIVE_STUDIO_AGENT_DRAWER").is_ok_and(|v| v == "1") {
                    d.open = true;
                }
                d
            },
            agent_activity_last_poll: Instant::now() - std::time::Duration::from_secs(10),
            rig_studio: crate::rig_studio::RigStudioState::new(has_gl, rig_credentials),
        };
        if let Ok(tpl) = std::env::var("CREATIVE_STUDIO_CANVAS_TEMPLATE") {
            let template = match tpl.trim().to_ascii_lowercase().as_str() {
                "storyboard" => Some(crate::canvas::DesignTemplate::CinemaStoryboard4),
                "promo" => Some(crate::canvas::DesignTemplate::GlassPromoCard),
                "cover" => Some(crate::canvas::DesignTemplate::ShortVideoCover),
                "poster" => Some(crate::canvas::DesignTemplate::MoonlightPoster),
                _ => None,
            };
            if let Some(t) = template {
                app.canvas_doc.apply_template(t);
            }
        }
        app.refresh_all();
        app.queue(Section::Video, "html_anim_templates", ApiCall::HtmlAnimTemplates);
        app.queue(Section::Video, "video_hardware", ApiCall::VideoHardware);
        app.queue(Section::Video, "video_presets", ApiCall::VideoPresets);
        app.queue(Section::Midi, "midi_templates", ApiCall::MidiTemplates);
        app.queue(Section::Midi, "midi_projects", ApiCall::MidiProjects);
        if app.selected == Section::RigStudio {
            app.rig_studio.on_enter(&app.api_origin);
        }
        app
    }

    /// 自动拉起 Core 之后，隔一会儿自己去复查一次。
    ///
    /// 为什么需要：`spawn` 成功只说明**进程起来了**，不等于它已经在监听。
    /// 实测踩过：拉起的 pid 确实活着、端口也在听，但界面因为「只报了一次已尝试启动」
    /// 而一直停在未连接 —— 用户会以为自动启动没用。
    ///
    /// 只复查一次（清掉时刻），避免变成轮询：真有别的问题时，反复重试会把机器拖重。
    fn recheck_core_if_due(&mut self) {
        let Some(due) = self.core_recheck_at else { return };
        if std::time::Instant::now() < due {
            // 时间还没到，让 egui 过一会儿再叫醒我们，别在这里忙等。
            return;
        }
        if self.core_connected {
            // 已经连上了，不用再复查。
            self.core_recheck_at = None;
            self.core_recheck_left = 0;
            return;
        }
        // ★ 重试**永不放弃**，只是越试越慢。
        //
        //   原来这里是「12 秒内没应答就彻底停手」—— 实测踩到了：
        //   GUI 先起、Core 10 秒后才就绪，界面上就一直挂着「Core 未连接」，
        //   而 Core 明明在跑（curl 打 / 是 200）。用户只能去点右上角「刷新」，
        //   但他不知道要点。
        //
        //   现在的节奏：前 6 次 2 秒一档（12 秒，覆盖正常冷启动），
        //   之后转 15 秒一档慢慢试。连上之后 recheck_at 会被清空（见上面 664 行），
        //   所以不会白转。
        if self.core_recheck_left > 0 {
            self.core_recheck_left -= 1;
            self.core_recheck_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
        } else {
            // 慢档：还在等，但不催了。文案要说清「还在试」，不是「放弃了」。
            self.core_state = "Core 未连接（仍在重试…）".to_owned();
            self.core_tone = WARN;
            self.core_recheck_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(15));
        }
        self.queue(Section::Home, "health", ApiCall::Health);
    }

    /// Core 刚就绪时，把首屏那几个请求补一遍。
    ///
    /// 只补「首屏要看的」，不是把 refresh_all 整个重跑 —— 视频项目、ComfyUI 状态
    /// 那些不急，重跑反而让界面闪。
    fn repaint_first_frame_if_pending(&mut self) {
        if !self.pending_first_paint {
            return;
        }
        self.pending_first_paint = false;
        if self.gallery_items.is_empty() {
            self.gallery_loading = true;
            self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
        }
        if self.profiles.is_empty() {
            self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
        }
    }

    fn queue(&self, section: Section, label: &str, call: ApiCall) {
        let _ = self.work_tx.send(WorkItem {
            section,
            label: label.to_owned(),
            origin: self.api_origin.clone(),
            call,
        });
    }

    /// 请求图库第一页（筛选条件变化时调用）。
    /// 收藏状态变化后重新取第一页（收藏筛选下做增量会与筛选条件打架）。
    /// 切换页面：进入图库时拉第一页。
    ///
    /// ★ 一定要拉，不能"有数据就跳过"：首页用 /gallery/recent 填过同一份
    /// gallery_items，那份只有 8 条、且走的是另一条构造路径。
    /// 直接复用会让图库显示成"首页的副本"，筛选与分页也都不对。
    fn go_to(&mut self, section: Section) {
        let entering_gallery = section == Section::Gallery && self.selected != Section::Gallery;
        let entering_storyboard = section == Section::Storyboard && self.selected != Section::Storyboard;
        let entering_video = section == Section::Video && self.selected != Section::Video;
        let entering_midi = section == Section::Midi && self.selected != Section::Midi;
        let entering_rig = section == Section::RigStudio && self.selected != Section::RigStudio;
        let entering_canvas = section == Section::Canvas && self.selected != Section::Canvas;
        self.selected = section;
        if entering_gallery && !self.gallery_loading {
            self.queue_gallery_page();
        }
        if entering_storyboard {
            self.queue(Section::Storyboard, "storyboard_list", ApiCall::StoryboardList);
            if self.gallery_items.is_empty() && !self.gallery_loading {
                self.queue_gallery_page();
            }
        }
        if entering_video {
            self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
            self.queue(Section::Video, "html_anim_templates", ApiCall::HtmlAnimTemplates);
            self.queue(Section::Video, "video_hardware", ApiCall::VideoHardware);
            self.queue(Section::Video, "video_presets", ApiCall::VideoPresets);
            self.sync_active_video_preview();
        }
        if entering_midi {
            self.queue(Section::Midi, "midi_templates", ApiCall::MidiTemplates);
            self.queue(Section::Midi, "midi_projects", ApiCall::MidiProjects);
            self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
        }
        if entering_rig {
            self.rig_studio.on_enter(&self.api_origin);
        }
        if entering_canvas {
            self.canvas_force_pull = false;
            self.queue(
                Section::Canvas,
                "canvas_get_state",
                ApiCall::CanvasGetState { session: "default".to_owned() },
            );
        }
    }

    fn sync_active_video_preview(&mut self) {
        let current = if !self.selected_project_id.is_empty() {
            self.video_project_views
                .iter()
                .find(|p| p.id == self.selected_project_id)
                .or_else(|| self.video_project_views.first())
        } else {
            self.video_project_views.first()
        };
        if let Some(proj) = current {
            self.video_preview.sync_project(
                &self.api_origin,
                &proj.id,
                &proj.updated_at,
                !proj.clips.is_empty(),
            );
        }
    }

    fn queue_gallery_refresh(&mut self) {
        self.gallery_thumbnail_requested.clear();
        self.gallery_preview_requested.clear();
        self.gallery_retry.clear();
        self.gallery_retry_attempts.clear();
        self.gallery_failed_keys.clear();
        self.queue(
            Section::Gallery,
            "gallery_page_head",
            ApiCall::GalleryPage {
                limit: 48,
                cursor: None,
                media: Some(self.gallery_media.clone()),
                query: Some(self.gallery_query.clone()),
                favorite: self.gallery_favorite_only.then(|| "yes".to_owned()),
                model: self.gallery_model_filter.clone(),
            },
        );
    }

    fn queue_gallery_page(&mut self) {
        self.gallery_next_cursor = None;
        self.gallery_items.clear();
        // ★ 必须同时清掉去重集合与失败计数，确保新翻页/切页可重新加载缩略图。
        self.gallery_thumbnail_requested.clear();
        self.gallery_preview_requested.clear();
        self.gallery_retry.clear();
        self.gallery_retry_attempts.clear();
        self.gallery_failed_keys.clear();
        self.gallery_selected = 0;
        self.gallery_loading = true;
        self.queue(
            Section::Gallery,
            "gallery_page_head",
            ApiCall::GalleryPage {
                limit: 48,
                cursor: None,
                media: Some(self.gallery_media.clone()),
                query: Some(self.gallery_query.clone()),
                favorite: self.gallery_favorite_only.then(|| "yes".to_owned()),
                model: self.gallery_model_filter.clone(),
            },
        );
    }

    /// 追加下一页（沿用上一次的 nextCursor）。
    fn queue_gallery_more(&mut self) {
        let Some(cursor) = self.gallery_next_cursor.clone() else { return; };
        self.gallery_page_cursor = Some(cursor.clone());
        self.gallery_loading = true;
        self.queue(
            Section::Gallery,
            "gallery_page_more",
            ApiCall::GalleryPage {
                limit: 48,
                cursor: Some(cursor),
                media: Some(self.gallery_media.clone()),
                query: Some(self.gallery_query.clone()),
                favorite: self.gallery_favorite_only.then(|| "yes".to_owned()),
                model: self.gallery_model_filter.clone(),
            },
        );
    }

    /// 把一页结果并入列表；append=false 表示这是第一页。
    fn apply_gallery_page(&mut self, page: api::GalleryPage, append: bool) {
        let mut old_textures: HashMap<String, (Option<egui::TextureHandle>, Option<egui::TextureHandle>)> =
            HashMap::new();
        if !append {
            for entry in self.gallery_items.drain(..) {
                if entry.texture.is_some() || entry.preview.is_some() {
                    old_textures.insert(entry.item.asset_id, (entry.texture, entry.preview));
                }
            }
            self.gallery_thumbnail_requested.clear();
            self.gallery_preview_requested.clear();
        }
        let incoming = page.items.len();
        for item in page.items {
            let key = format!("{}:{}", item.job_id, item.asset_id);
            let (texture, preview) = old_textures.remove(&item.asset_id).unwrap_or((None, None));
            if texture.is_some() {
                self.gallery_thumbnail_requested.insert(key.clone());
            }
            if preview.is_some() {
                self.gallery_preview_requested.insert(key);
            }
            self.gallery_items.push(GalleryEntry {
                item,
                texture,
                thumbnail_loading: false,
                preview,
                preview_loading: false,
            });
        }
        self.gallery_total = page.total;
        self.gallery_next_cursor = page.next_cursor;
        self.gallery_loading = false;
        self.gallery_page_cursor = None;
        // 从当前这页数据归纳「来源」分类（模型名 → 数量），按数量降序。
        // 无 model 的条目（老数据）不参与分类 —— 给它们编一个「未知」反倒让人以为是个真来源。
        let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
        for entry in &self.gallery_items {
            if let Some(model) = entry.item.model.as_deref().filter(|m| !m.is_empty()) {
                *counts.entry(model.to_owned()).or_insert(0) += 1;
            }
        }
        let mut facets: Vec<(String, usize)> = counts.into_iter().collect();
        facets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.gallery_model_facets = facets;
        // 只补前 24 张缩略图：一次并发太多请求会把这台机器拖慢
        let start = if append { self.gallery_items.len().saturating_sub(incoming) } else { 0 };
        let end = self.gallery_items.len().min(start + 24);
        for index in start..end {
            self.queue_gallery_thumbnail(index);
        }
    }

    /// 取选中作品的原图，用来做中央预览。
    ///
    /// 网格用的是缩略图（320px 左右，铺一屏便宜）；把它放大到整屏必然糊，
    /// 所以大图单独取一次：下载原图时顺带带回 1024px 的预览像素，
    /// 解码成本已经在那条路径里付过，这里只建纹理。
    fn queue_gallery_preview(&mut self, index: usize) {
        let Some(entry) = self.gallery_items.get(index) else { return };
        if entry.preview.is_some() || entry.preview_loading {
            return;
        }
        let key = format!("{}:{}", entry.item.job_id, entry.item.asset_id);
        if !self.gallery_preview_requested.insert(key.clone()) {
            return;
        }
        let job_id = entry.item.job_id.clone();
        let asset_id = entry.item.asset_id.clone();
        if let Some(entry) = self.gallery_items.get_mut(index) {
            entry.preview_loading = true;
        }
        self.queue(
            Section::Gallery,
            &format!("gallery_preview:{key}"),
            ApiCall::GalleryPreview { job_id, asset_id },
        );
    }

    fn queue_gallery_thumbnail(&mut self, index: usize) {
        let Some(item) = self.gallery_items.get(index).map(|entry| entry.item.clone()) else { return; };
        let key = format!("{}:{}", item.job_id, item.asset_id);
        if self.gallery_failed_keys.contains(&key) {
            return;
        }
        if self.gallery_items.get(index).is_some_and(|entry| entry.texture.is_some())
            || !self.gallery_thumbnail_requested.insert(key.clone())
        {
            return;
        }
        if let Some(entry) = self.gallery_items.get_mut(index) { entry.thumbnail_loading = true; }
        self.queue(
            Section::Home,
            &format!("gallery_thumbnail:{key}"),
            ApiCall::GalleryThumbnail { job_id: item.job_id, asset_id: item.asset_id, edge: Some(640) },
        );
    }

    /// 记录一次缩略图拉取失败；累计达 4 次则拉黑本轮重试，根治无限死循环风暴。
    fn record_gallery_thumbnail_failure(&mut self, key: &str) {
        let attempts = self
            .gallery_retry_attempts
            .entry(key.to_owned())
            .and_modify(|count| *count = count.saturating_add(1))
            .or_insert(1);
        let attempt = *attempts;
        self.gallery_retry.retain(|(existing, _, _)| existing != key);
        if attempt >= 4 {
            self.gallery_failed_keys.insert(key.to_owned());
            self.gallery_thumbnail_requested.insert(key.to_owned());
        } else {
            self.gallery_thumbnail_requested.remove(key);
            let delay_ms = 260u64 * u64::from(attempt);
            self.gallery_retry.push((
                key.to_owned(),
                Instant::now() + Duration::from_millis(delay_ms),
                attempt,
            ));
        }
        if let Some(entry) = self
            .gallery_items
            .iter_mut()
            .find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key)
        {
            entry.thumbnail_loading = false;
        }
    }

    fn request_gallery_asset(&mut self, open: bool, destination: Option<PathBuf>) {
        let Some(item) = self.gallery_items.get(self.gallery_selected).map(|entry| entry.item.clone()) else { return; };
        let key = format!("{}:{}", item.job_id, item.asset_id);
        if open { self.gallery_open_after_download.insert(key.clone()); }
        if let Some(destination) = destination { self.gallery_save_targets.insert(key.clone(), destination); }
        if let Some(path) = self.generated_assets.iter().find(|asset| asset.job_id == item.job_id && asset.asset_id == item.asset_id).map(|asset| asset.temp_path.clone()) {
            self.finish_gallery_asset_actions(&key, &path);
            return;
        }
        if self.requested_assets.insert(key.clone()) {
            self.queue(
                Section::Home,
                &format!("asset_download:{key}"),
                ApiCall::DownloadAsset { job_id: item.job_id, asset_id: item.asset_id },
            );
        }
    }

    fn push_edit_file(&mut self, path: PathBuf) {
        const MAX_REFS: usize = 5;
        if self.edit_files.len() >= MAX_REFS || self.edit_files.contains(&path) {
            return;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
            return;
        }
        self.edit_files.push(path);
    }

    fn continue_editing_asset(
        &mut self,
        job_id: &str,
        asset_id: &str,
        prompt: Option<String>,
        model: Option<String>,
    ) {
        if let Some(p) = prompt.filter(|t| !t.trim().is_empty()) {
            self.image_prompt = p;
        }
        if let Some(m) = model.filter(|t| !t.trim().is_empty()) {
            self.image_model = m;
        }
        self.image_mode = ImageMode::Edit;
        self.gif_mode = false;
        self.selected = Section::CloudImage;
        let key = format!("{job_id}:{asset_id}");
        if let Some(path) = self
            .generated_assets
            .iter()
            .find(|a| a.job_id == job_id && a.asset_id == asset_id)
            .map(|a| a.temp_path.clone())
        {
            self.push_edit_file(path);
            return;
        }
        self.gallery_edit_after_download.insert(key.clone());
        if self.requested_assets.insert(key.clone()) {
            self.queue(
                Section::CloudImage,
                &format!("asset_download:{key}"),
                ApiCall::DownloadAsset {
                    job_id: job_id.to_owned(),
                    asset_id: asset_id.to_owned(),
                },
            );
        }
    }

    fn finish_gallery_asset_actions(&mut self, key: &str, source: &PathBuf) {
        if self.gallery_open_after_download.remove(key) {
            if let Err(_error) = open_asset_with_system(source) {
                self.save_status = "无法在系统应用中打开该文件，请检查系统文件关联设置。".to_owned();
            }
        }
        if self.gallery_edit_after_download.remove(key) {
            self.push_edit_file(source.clone());
            self.save_status = "已将作品加载到参考图区，可继续编辑。".to_owned();
        }
        if let Some(destination) = self.gallery_save_targets.remove(key) {
            self.queue(
                Section::Home,
                &format!("asset_save:{key}"),
                ApiCall::SaveLocalAsset { source: source.clone(), destination },
            );
        }
    }

    fn refresh_all(&mut self) {
        self.gallery_loading = true;
        self.gallery_retry.clear();
        self.gallery_retry_attempts.clear();
        self.gallery_failed_keys.clear();
        self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
        self.queue(Section::CloudImage, "health", ApiCall::Health);
        self.queue(Section::Profiles, "capabilities", ApiCall::Capabilities);
        self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
        self.queue(
            Section::PromptWorkbench,
            "prompt_catalog",
            ApiCall::PromptCatalog,
        );
        self.queue(Section::ComfyUi, "comfy_status", ApiCall::ComfyStatus);
        self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
        self.queue(Section::Video, "video_hardware", ApiCall::VideoHardware);
        self.queue(Section::Video, "video_presets", ApiCall::VideoPresets);
        self.queue(Section::Midi, "midi_templates", ApiCall::MidiTemplates);
        self.queue(Section::Midi, "midi_projects", ApiCall::MidiProjects);
        self.queue(Section::Storyboard, "storyboard_list", ApiCall::StoryboardList);
        self.queue(
            self.selected,
            "agent_activity",
            ApiCall::AgentActivity {
                limit: 50,
                since_seq: None,
            },
        );
    }

    fn poll_results(&mut self, ctx: &egui::Context) {
        while let Ok(result) = self.result_rx.try_recv() {
            self.accept_result(ctx, result);
        }
        self.queue_due_gallery_retries();
        self.queue_due_job_polls();
        self.queue_due_comfy_history();
    }

    fn queue_due_comfy_history(&mut self) {
        let due = self.comfy_history_next_poll.is_some_and(|time| time <= Instant::now());
        if !due || self.comfy_history_in_flight || self.comfy_history_polls_left == 0 || self.comfy_prompt_id.is_empty() {
            return;
        }
        self.comfy_history_next_poll = None;
        self.comfy_history_polls_left -= 1;
        self.comfy_history_in_flight = true;
        self.queue(Section::ComfyUi, "comfy_history", ApiCall::ComfyHistory { prompt_id: self.comfy_prompt_id.clone() });
    }

    /// 到点了就重发失败的缩略图请求。
    fn queue_due_gallery_retries(&mut self) {
        if self.gallery_retry.is_empty() {
            return;
        }
        let now = Instant::now();
        let due: Vec<String> = self
            .gallery_retry
            .iter()
            .filter(|(_, when, _)| *when <= now)
            .map(|(key, _, _)| key.clone())
            .collect();
        for key in due {
            self.gallery_retry.retain(|(existing, _, _)| existing != &key);
            if self.gallery_failed_keys.contains(&key) {
                continue;
            }
            let Some(index) = self
                .gallery_items
                .iter()
                .position(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key)
            else {
                continue;
            };
            if self.gallery_items[index].texture.is_some() {
                continue;
            }
            // 重试要绕过去重集合，否则会被自己挡住
            self.gallery_thumbnail_requested.remove(&key);
            self.gallery_items[index].thumbnail_loading = false;
            self.queue_gallery_thumbnail(index);
        }
    }

    fn queue_due_job_polls(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, job)| !job.poll_in_flight && job.next_poll.is_some_and(|time| time <= now))
            .map(|(job_id, _)| job_id.clone())
            .collect();
        for job_id in due {
            if let Some(job) = self.jobs.get_mut(&job_id) {
                job.poll_in_flight = true;
                job.next_poll = None;
            }
            self.queue(
                Section::CloudImage,
                &format!("job_status:{job_id}"),
                ApiCall::JobStatus { job_id },
            );
        }
    }

    fn accept_result(&mut self, ctx: &egui::Context, result: WorkResult) {
        let label = result.label;
        match result.result {
            Err(error) => {
                if label == "health" {
                    // ★ 连不上时**自己尝试拉起一次** Core，而不是让用户去双击脚本。
                    //
                    //   为什么：Core 是本地服务、GUI 是它唯一的客户端，让用户手动去
                    //   双击一个脚本是把这个负担推给了不该承担的人。实测里我自己就
                    //   在这上面反复卡住 —— 用户只会更糟。
                    //
                    //   只试一次（auto_spawn_attempted），避免「连不上→拉起→还连不上→再拉起」
                    //   的循环：那样会把机器拖死，而且掩盖真正的原因。
                    if !self.auto_spawn_attempted {
                        self.auto_spawn_attempted = true;
                        match spawn_local_core() {
                            Ok(pid) => {
                                self.core_state = format!("Core 未连接，已尝试启动（pid {pid}），正在等它就绪…");
                                self.core_tone = WARN;
                                // 2 秒后开始复查，最多 6 次（共约 12 秒）。
                                // 端口从「进程在」到「能应答」通常 1–3 秒，但冷启动可能更久。
                                self.core_recheck_at =
                                    Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
                                self.core_recheck_left = 6;
                            }
                            Err(reason) => {
                                self.core_state = format!("Core 未连接（自动启动失败：{reason}）");
                                self.core_tone = ERR;
                            }
                        }
                    } else {
                        self.core_connected = false;
                        self.core_state = "Core 未连接".to_owned();
                        self.core_tone = ERR;
                    }
                }
                if label == "gallery_recent" || label == "gallery_page_head" || label == "gallery_page_more" {
                    self.gallery_loading = false;
                }
                if let Some(key) = label.strip_prefix("gallery_thumbnail:") {
                    self.record_gallery_thumbnail_failure(key);
                }
                if let Some(tex_key) = label.strip_prefix("canvas_texture:") {
                    let attempts = self
                        .gallery_retry_attempts
                        .entry(format!("canvas:{tex_key}"))
                        .and_modify(|c| *c = c.saturating_add(1))
                        .or_insert(1);
                    if *attempts < 4 {
                        self.canvas_texture_requested.remove(tex_key);
                    }
                }
                if label == "canvas_get_state" {
                    self.canvas_force_pull = false;
                }
                if let Some(job_id) = label.strip_prefix("job_status:") {
                    if let Some(job) = self.jobs.get_mut(job_id) {
                        job.poll_in_flight = false;
                        job.next_poll = Some(Instant::now() + Duration::from_secs(3));
                    }
                }
                if let Some(asset_key) = label.strip_prefix("asset_download:") {
                    self.requested_assets.remove(asset_key);
                }
                if label == "comfy_import" {
                    self.comfy_import_in_flight = false;
                    self.comfy_import_job_id = None;
                }
                if label == "comfy_history" {
                    self.comfy_history_in_flight = false;
                    self.comfy_history_next_poll = (self.comfy_history_polls_left > 0)
                        .then(|| Instant::now() + Duration::from_secs(3));
                }
                if label == "discover_models" {
                    self.model_discovering = false;
                }
                if label == "profile_save" {
                    self.sync_draft_on_profiles_refresh = false;
                    self.last_saved_profile_id = None;
                    if let Some((_, credential)) = self.pending_credential_save.take() {
                        if self.provider_credential.trim().is_empty() {
                            self.provider_credential = credential.to_string();
                        }
                        self.save_status = "渠道信息保存失败，密钥尚未写入（已为你保留在输入框中）".to_owned();
                    } else {
                        self.save_status = "渠道信息保存失败，请查看下方错误详情".to_owned();
                    }
                }
                if label == "provider_credential_save" {
                    self.save_status = "服务商密钥写入失败，请查看下方错误详情".to_owned();
                }
                let status = friendly_api_error(&error);
                let message = friendly_error_code(&error.code);
                let code = error.code.clone();
                let request_id = error.request_id.clone();
                self.results.insert(
                    label,
                    ResultView {
                        tone: ERR,
                        status,
                        body: Some(serde_json::json!({"error": {"code": code, "message": message, "requestId": request_id}})),
                    },
                );
            }
            Ok(mut reply) => {
                let (mut tone, mut status) = response_status(&reply);
                if label.starts_with("asset_save:") {
                    self.save_status = if tone == ERR { "另存失败，查看下方错误详情" } else { "作品已另存" }.to_owned();
                }
                // 打包下载的反馈必须落到 save_status 上，否则用户点了按钮后
                // 界面上什么都不会变 —— 他会以为没点着，然后再点一次。
                if label == "gallery_zip" {
                    if tone == ERR {
                        self.save_status = "打包下载失败，查看下方错误详情".to_owned();
                    } else {
                        let bytes = reply.body.get("bytes").and_then(|value| value.as_u64()).unwrap_or(0);
                        let skipped = reply.body.get("skipped").and_then(|value| value.as_u64()).unwrap_or(0);
                        let size = if bytes >= 1024 * 1024 {
                            format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
                        } else {
                            format!("{} KB", bytes / 1024)
                        };
                        self.save_status = if skipped > 0 {
                            // 少了几张要说清 —— 静默少一张比整包失败更让人困惑。
                            format!("已打包 {size}（有 {skipped} 张取不到，已跳过）")
                        } else {
                            format!("已打包 {size}")
                        };
                    }
                }
                if label == "gallery_recent" {
                    self.gallery_loading = false;
                    if reply.http_status < 400 {
                        if let Some(items) = decode_gallery_items(&reply.body) {
                            let newest = items.first().map(|item| item.asset_id.clone());
                            if let Some(id) = newest {
                                self.known_latest_asset = Some(id);
                            }
                            self.gallery_items = items.into_iter().take(8)
                                .map(|item| GalleryEntry { item, texture: None, thumbnail_loading: false, preview: None, preview_loading: false }).collect();
                            self.gallery_selected = 0;
                            self.gallery_thumbnail_requested.clear();
                            self.gallery_retry.clear();
                            self.gallery_retry_attempts.clear();
                            self.gallery_failed_keys.clear();
                            for index in 0..self.gallery_items.len() {
                                self.queue_gallery_thumbnail(index);
                            }
                        } else {
                            tone = ERR;
                            status = "Core 返回的最近作品列表格式无效。".to_owned();
                        }
                    }
                }
                if label == "live_gallery_sync" {
                    if reply.http_status < 400 {
                        if let Some(items) = decode_gallery_items(&reply.body) {
                            let newest = items.first().map(|item| item.asset_id.clone());
                            let changed = newest.is_some()
                                && self.known_latest_asset.is_some()
                                && newest != self.known_latest_asset;
                            if self.known_latest_asset.is_none() {
                                self.known_latest_asset = newest;
                            } else if changed {
                                let new_id = newest.unwrap_or_default();
                                self.known_latest_asset = Some(new_id.clone());
                                // 用户在图库分页/搜索/筛选态时不暴力覆盖当前视图，仅轻提示有新稿
                                let preserve_gallery_view = self.selected == Section::Gallery
                                    && (!self.gallery_query.trim().is_empty()
                                        || !self.gallery_media.trim().is_empty()
                                        || self.gallery_favorite_only
                                        || self.gallery_model_filter.is_some()
                                        || self.gallery_items.len() > 8);
                                if !preserve_gallery_view {
                                    // 复用已有纹理，避免把旧缩略图刷闪
                                    let mut old_map: HashMap<String, GalleryEntry> = self
                                        .gallery_items
                                        .drain(..)
                                        .map(|e| (e.item.asset_id.clone(), e))
                                        .collect();
                                    self.gallery_items = items
                                        .into_iter()
                                        .take(8)
                                        .map(|item| {
                                            if let Some(mut existing) = old_map.remove(&item.asset_id) {
                                                existing.item = item;
                                                existing
                                            } else {
                                                GalleryEntry {
                                                    item,
                                                    texture: None,
                                                    thumbnail_loading: false,
                                                    preview: None,
                                                    preview_loading: false,
                                                }
                                            }
                                        })
                                        .collect();
                                    self.gallery_selected = 0;
                                    // 对所有无纹理的新稿全部排队缩略图，不再只排队第 0 张
                                    for idx in 0..self.gallery_items.len() {
                                        if self.gallery_items[idx].texture.is_none() {
                                            self.queue_gallery_thumbnail(idx);
                                        }
                                    }
                                    self.queue_gallery_preview(0);
                                }
                                self.companion_toast = Some((
                                    new_id,
                                    "Agent 刚递来一张新稿 · 点击查看".to_owned(),
                                    Instant::now(),
                                ));
                            }
                        }
                    }
                }
                if label == "gallery_page_head" || label == "gallery_page_more" {
                    // ★ 这段原来缺失：请求发得出去，但没有任何人把回来的数据写进列表，
                    // 于是图库永远停在"正在读取作品…"。
                    let append = label.ends_with("_more");
                    self.gallery_loading = false;
                    if reply.http_status < 400 {
                        match decode_gallery_page(&reply.body) {
                            Some(page) => self.apply_gallery_page(page, append),
                            None => {
                                tone = ERR;
                                status = "Core 返回的作品分页格式无效。".to_owned();
                            }
                        }
                    }
                }
                if label == "discover_models" {
                    self.model_discovering = false;
                    if reply.http_status < 400 {
                        let data = reply.body.get("data").cloned().unwrap_or(Value::Null);
                        self.discovered_models = data
                            .get("models")
                            .and_then(Value::as_array)
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        // ★ 拉到模型之后要顺手把「图片模型」填上。
                        //
                        //   2026-12-01 实测踩到：用户地址填对、key 填对、点「拉取模型列表」
                        //   拉到 6 个模型，然后点「保存渠道信息」—— 回 400 invalid_request。
                        //
                        //   因为 `validate_profile` 要求 `model` 非空，而那个框只有用户
                        //   手打才会填。拉取成功**只把结果放进下面的候选按钮**，一个字都不回填。
                        //   用户看着「拉到 6 个模型」以为成了，其实还差最关键的那个字段。
                        //
                        //   这里：拉到就自动选第一个当默认模型；用户已经填了就不覆盖。
                        if self.profile_draft.model.trim().is_empty() {
                            if let Some(first) = self.discovered_models.first().cloned() {
                                self.profile_draft.model = first;
                            }
                        }
                        // 顺手给默认模型建一条完整推荐能力行，避免落入全空壳导致参考图编辑失效。
                        let default_model = self.profile_draft.model.trim().to_owned();
                        if !default_model.is_empty() {
                            self.ensure_draft_model_capabilities(&default_model);
                        }
                    }
                }
                if label == "canvas_digest" && reply.http_status < 400 {
                    // digest 是纯文本（Core 那边刻意不带坐标），原样显示即可。
                    let data = reply.body.get("data").cloned().unwrap_or(Value::Null);
                    self.canvas_digest = match data {
                        Value::String(text) => text,
                        other => other.get("digest").and_then(Value::as_str).unwrap_or("").to_owned(),
                    };
                }
                if let Some(raw_key) = label.strip_prefix("canvas_texture:") {
                    // 画布缩略图：同时按原始 key（如 job_id:asset_id）与 asset_id 写入缓存，双键命中零漏图。
                    let raw_key = raw_key.to_owned();
                    if let Some(preview) = reply.thumbnail_preview.take() {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [preview.width, preview.height],
                            &preview.rgba,
                        );
                        let texture = ctx.load_texture(
                            format!("canvas_{}", raw_key.replace(':', "_")),
                            image,
                            egui::TextureOptions::LINEAR,
                        );
                        if let Some((_, asset_part)) = raw_key.split_once(':') {
                            self.canvas_textures
                                .insert(asset_part.to_owned(), texture.clone());
                        }
                        self.canvas_textures.insert(raw_key.clone(), texture);
                        self.gallery_retry_attempts
                            .remove(&format!("canvas:{raw_key}"));
                    } else {
                        let attempts = self
                            .gallery_retry_attempts
                            .entry(format!("canvas:{raw_key}"))
                            .and_modify(|c| *c = c.saturating_add(1))
                            .or_insert(1);
                        if *attempts < 4 {
                            self.canvas_texture_requested.remove(&raw_key);
                        }
                    }
                }
                if let Some(key) = label.strip_prefix("gallery_thumbnail:") {
                    let is_selected = self.gallery_items.get(self.gallery_selected)
                        .is_some_and(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key);
                    let texture = reply.thumbnail_preview.take().map(|preview| {
                        let image = egui::ColorImage::from_rgba_unmultiplied([preview.width, preview.height], &preview.rgba);
                        if is_selected {
                            self.backdrop.rebuild(ctx, &image, key);
                        }
                        ctx.load_texture(format!("gallery_{}", key.replace(':', "_")), image, egui::TextureOptions::LINEAR)
                    });
                    let texture_loaded = texture.is_some();
                    if let Some(entry) = self.gallery_items.iter_mut().find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key) {
                        entry.thumbnail_loading = false;
                        if texture_loaded {
                            entry.texture = texture;
                        }
                    }
                    if texture_loaded {
                        // 成功加载后保留在 gallery_thumbnail_requested，彻底避免切页/重绘重复请求
                        self.gallery_retry_attempts.remove(key);
                        self.gallery_failed_keys.remove(key);
                        self.gallery_retry.retain(|(existing, _, _)| existing != key);
                    } else {
                        self.record_gallery_thumbnail_failure(key);
                    }
                }
                if let Some(key) = label.strip_prefix("gallery_preview:") {
                    // 高清预览：1280 边长，建纹理后缓存在条目上，
                    // 之后切回同一张直接用，不再冷加载。
                    let texture = reply.thumbnail_preview.take().map(|preview| {
                        let image = egui::ColorImage::from_rgba_unmultiplied([preview.width, preview.height], &preview.rgba);
                        ctx.load_texture(format!("preview_{}", key.replace(':', "_")), image, egui::TextureOptions::LINEAR)
                    });
                    let loaded = texture.is_some();
                    if let Some(entry) = self.gallery_items.iter_mut().find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key) {
                        entry.preview_loading = false;
                        entry.preview = texture;
                    }
                    if !loaded {
                        self.gallery_preview_requested.remove(key);
                    }
                }
                if tone == ERR {
                    if let Some(key) = label.strip_prefix("gallery_preview:") {
                        self.gallery_preview_requested.remove(key);
                        if let Some(entry) = self.gallery_items.iter_mut().find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key) {
                            entry.preview_loading = false;
                        }
                    }
                    if let Some(asset_key) = label.strip_prefix("asset_download:") {
                        self.requested_assets.remove(asset_key);
                    }
                }
                if let Some(job_id) = label.strip_prefix("job_status:") {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        self.accept_job_receipt(receipt);
                    } else if let Some(job) = self.jobs.get_mut(job_id) {
                        job.poll_in_flight = false;
                        job.next_poll = (reply.http_status < 400)
                            .then(|| Instant::now() + Duration::from_secs(3));
                    }
                } else if let Some(receipt) = api::decode_job_receipt(&reply) {
                    self.accept_job_receipt(receipt);
                }
                if let Some(mut asset) = reply.downloaded_asset.take() {
                    let asset_key = format!("{}:{}", asset.job_id, asset.asset_id);
                    let source_path = asset.temp_path.clone();
                    if self.inpaint_pending_gallery_key.as_ref()
                        == Some(&(asset.job_id.clone(), asset.asset_id.clone()))
                    {
                        self.inpaint_pending_gallery_key = None;
                        if self.inpaint_mask.open {
                            self.inpaint_mask.source_path = Some(source_path.clone());
                        }
                    }
                    if asset.is_gif && !self.gif_players.contains_key(&asset_key) {
                        if let Some(player) = decode_gif_player(ctx, &asset_key, &source_path) {
                            self.gif_players.insert(asset_key.clone(), player);
                        }
                    }
                    let texture = asset.preview.take().map(|preview| {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [preview.width, preview.height],
                            &preview.rgba,
                        );
                        ctx.load_texture(
                            format!("asset_{}", asset.asset_id),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    if !self.generated_assets.iter().any(|item| item.job_id == asset.job_id && item.asset_id == asset.asset_id) {
                        self.generated_assets.push(GeneratedAsset {
                            job_id: asset.job_id,
                            asset_id: asset.asset_id,
                            media_type: asset.media_type,
                            file_name: asset.file_name,
                            temp_path: asset.temp_path,
                            byte_len: asset.byte_len,
                            is_gif: asset.is_gif,
                            texture,
                        });
                    }
                    self.finish_gallery_asset_actions(&asset_key, &source_path);
                }
                if label == "comfy_options" {
                    if reply.http_status < 400 {
                        // Core 在任一路失败时返回空数组，这里照收 —— 界面降级成手填，
                        // 比整块报错让人不知所措要好。
                        let pick = |key: &str| -> Vec<String> {
                            reply.body["data"][key]
                                .as_array()
                                .map(|rows| rows.iter().filter_map(|row| row.as_str().map(str::to_owned)).collect())
                                .unwrap_or_default()
                        };
                        self.comfy_params.ckpt_options = pick("ckpt");
                        self.comfy_params.sampler_options = pick("sampler");
                        self.comfy_params.scheduler_options = pick("scheduler");
                        if !self.comfy_params.ckpt_options.is_empty() && self.comfy_params.ckpt.is_empty() {
                            self.comfy_params.ckpt = self.comfy_params.ckpt_options[0].clone();
                        }
                    }
                }
                if label == "comfy_generate" {
                    // 宽高被吸附时 Core 会在 adjustments 里说明，抓出来给用户看，
                    // 否则「我填 900 结果出 896」会像 bug。
                    self.comfy_adjustments = reply.body["data"]["adjustments"]
                        .as_array()
                        .map(|rows| rows.iter().filter_map(|row| row.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default();
                    // 回填实际用的 seed：-1 随机出来的那个值必须能让用户复现
                    if let Some(seed) = reply.body["data"]["seed"].as_i64() {
                        if seed >= 0 {
                            self.comfy_params.seed = seed;
                        }
                    }
                }
                if label == "comfy_import" {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        if is_terminal_job_state(&receipt.state) {
                            self.comfy_import_in_flight = false;
                            self.comfy_import_job_id = None;
                        } else {
                            self.comfy_import_job_id = Some(receipt.job_id);
                        }
                    } else {
                        self.comfy_import_in_flight = false;
                        self.comfy_import_job_id = None;
                    }
                }
                if label == "comfy_generate" && reply.http_status < 400 {
                    if let Some(prompt_id) = api::response_data(&reply)
                        .get("promptId")
                        .and_then(Value::as_str)
                        .filter(|id| valid_comfy_prompt_id(id))
                    {
                        self.comfy_prompt_id = prompt_id.to_owned();
                        self.comfy_history_polls_left = 30;
                        self.comfy_history_next_poll = Some(Instant::now() + Duration::from_secs(1));
                    }
                }
                if label == "comfy_history" {
                    self.comfy_history_in_flight = false;
                    let state = api::response_data(&reply).get("state").and_then(Value::as_str).unwrap_or("unknown");
                    let terminal = matches!(state, "succeeded" | "failed" | "completed");
                    self.comfy_history_next_poll = (reply.http_status < 400 && !terminal && self.comfy_history_polls_left > 0)
                        .then(|| Instant::now() + Duration::from_secs(2));
                    if reply.http_status >= 400 || terminal || self.comfy_history_polls_left == 0 {
                        self.comfy_history_polls_left = 0;
                    }
                    if reply.http_status < 400 && matches!(state, "succeeded" | "completed") {
                        self.gallery_loading = true;
                        self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
                    }
                }
                if label == "capabilities" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    if let Some(video) = data.get("video") {
                        let avail = video.get("available").and_then(Value::as_bool);
                        let reason = video.get("reason").and_then(Value::as_str).unwrap_or("");
                        self.video_ffmpeg_available = Some(!reason.contains("unavailable"));
                        self.video_export_enabled = avail == Some(true) || reason.contains("export is enabled");
                    }
                }
                if label == "canvas_push" && reply.http_status < 400 && self.canvas_push_due.is_none() {
                    self.canvas_dirty = false;
                }
                if label == "canvas_get_state" {
                    let force = std::mem::take(&mut self.canvas_force_pull);
                    if reply.http_status < 400 && (force || !self.canvas_dirty) {
                        let data = api::response_data(&reply);
                        if !data.is_null() {
                            if self.canvas_doc.apply_remote_state(&reply.body) {
                                self.canvas_dirty = false;
                                self.canvas_push_due = None;
                                self.design_board.status_note =
                                    "已拉取 Agent / Core 最新设计板状态".to_owned();
                            }
                        }
                    }
                }
                if label == "video_hardware" && reply.http_status < 400 {
                    if let Some((display_name, accelerated)) =
                        crate::video_studio::parse_video_hardware_json(&reply.body)
                    {
                        self.video_hw_label = Some(display_name);
                        self.video_hw_accelerated = accelerated;
                    }
                }
                if label == "video_presets" && reply.http_status < 400 {
                    let presets = crate::video_studio::parse_director_presets_json(&reply.body);
                    if !presets.is_empty() {
                        self.director_presets = presets;
                    }
                }
                if label == "video_projects" && reply.http_status < 400 {
                    self.video_project_views = crate::video_studio::parse_projects_json(&reply.body);
                    if (self.selected_project_id.is_empty()
                        || !self.video_project_views.iter().any(|p| p.id == self.selected_project_id))
                        && !self.video_project_views.is_empty()
                    {
                        self.selected_project_id = self.video_project_views[0].id.clone();
                    }
                    if self.selected == Section::Video {
                        self.sync_active_video_preview();
                    }
                }
                if matches!(
                    label.as_str(),
                    "video_create"
                        | "video_edit"
                        | "video_undo"
                        | "video_redo"
                        | "video_clip_attach"
                        | "video_attach_gallery"
                ) && reply.http_status < 400
                {
                    if let Some(proj) = crate::video_studio::parse_project_json(&reply.body) {
                        self.selected_project_id = proj.id.clone();
                        if label == "video_undo" {
                            self.video_status_banner = format!("已撤回编辑（剩余可撤回 {} 步）", proj.undo_count);
                        } else if label == "video_redo" {
                            self.video_status_banner = format!("已恢复编辑（剩余可恢复 {} 步）", proj.redo_count);
                        }
                        if let Some(existing) = self.video_project_views.iter_mut().find(|p| p.id == proj.id) {
                            *existing = proj;
                        } else {
                            self.video_project_views.insert(0, proj);
                        }
                        if self.selected == Section::Video {
                            self.sync_active_video_preview();
                        }
                    }
                }
                if label == "video_delete_project" && reply.http_status < 400 {
                    self.selected_project_id.clear();
                    self.video_status_banner = "视频工程已删除".to_owned();
                    self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                }
                if label == "video_audio_upload" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    if let Some(media_id) = data.get("mediaId").and_then(Value::as_str) {
                        let name = data.get("name").and_then(Value::as_str).unwrap_or("BGM 音轨").to_owned();
                        let duration_ms = data.get("durationMs").and_then(Value::as_u64).unwrap_or(10_000).max(500);
                        let pid = self
                            .video_pending_audio_project
                            .take()
                            .unwrap_or_else(|| self.selected_project_id.clone());
                        if !pid.is_empty() {
                            let audio_edit = serde_json::json!({
                                "operation": "add_audio",
                                "audio": {
                                    "id": uuid::Uuid::new_v4().to_string(),
                                    "mediaId": media_id,
                                    "name": name,
                                    "sourceDurationMs": duration_ms,
                                    "startMs": 0,
                                    "inMs": 0,
                                    "outMs": duration_ms,
                                    "volume": 0.85,
                                    "fadeInMs": 400,
                                    "fadeOutMs": 600
                                }
                            });
                            self.queue(
                                Section::Video,
                                "video_edit",
                                ApiCall::VideoEditJson { project_id: pid, edit: audio_edit },
                            );
                            self.video_status_banner = "音频已上传并加入 A1 音轨".to_owned();
                        }
                    }
                }
                if label == "video_frame" && reply.http_status < 400 {
                    if let Some(pixels) = reply.thumbnail_preview.clone() {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [pixels.width, pixels.height],
                            &pixels.rgba,
                        );
                        self.video_monitor_tex = Some(ctx.load_texture(
                            "video_monitor_frame",
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
                if label == "html_anim_templates" && reply.http_status < 400 {
                    let parsed = crate::video_studio::parse_html_templates_json(&reply.body);
                    if !parsed.is_empty() {
                        self.html_templates = parsed;
                    }
                }
                if label == "video_config" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    if let Some(enabled) = data.get("allowExport").and_then(Value::as_bool) {
                        self.video_export_enabled = enabled;
                        self.video_status_banner = if enabled {
                            "已开启本机 FFmpeg 视频导出".to_owned()
                        } else {
                            "已关闭本机 FFmpeg 视频导出".to_owned()
                        };
                    }
                }
                if label == "video_export" && reply.http_status < 400 {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        self.video_export_job_id = Some(receipt.job_id);
                        self.video_status_banner = "已提交 FFmpeg 工业合成导出任务".to_owned();
                    }
                }
                if label == "video_generate" && reply.http_status < 400 {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        self.video_ai_job_id = Some(receipt.job_id);
                        self.video_status_banner = "已提交云端 AI 视频生成任务，正在实时轮询进度".to_owned();
                    }
                }
                if label == "html_anim_render" && reply.http_status < 400 {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        self.video_html_job_id = Some(receipt.job_id);
                        self.video_status_banner = "正在调用无头浏览器 + FFmpeg 逐帧渲染 HTML 代码动画".to_owned();
                    }
                }
                if label == "video_upload" && reply.http_status < 400 {
                    self.video_file = None;
                    if let Some(media_id) = api::response_data(&reply).get("mediaId").and_then(Value::as_str) {
                        if !media_id.is_empty() && !self.selected_project_id.is_empty() {
                            self.queue(Section::Video, "video_clip_attach", ApiCall::VideoAddClip {
                                project_id: self.selected_project_id.clone(),
                                media_id: media_id.to_owned(),
                            });
                        }
                    }
                }
                if label == "video_create" && reply.http_status < 400 {
                    if let Some(id) = api::response_data(&reply).get("id").and_then(Value::as_str) {
                        self.selected_project_id = id.to_owned();
                    }
                }
                if label == "midi_templates" && reply.http_status < 400 {
                    let parsed = crate::midi_studio::parse_midi_templates_json(&reply.body);
                    if !parsed.is_empty() {
                        self.midi_templates = parsed;
                    }
                }
                if label == "midi_projects" && reply.http_status < 400 {
                    self.midi_projects = crate::midi_studio::parse_midi_projects_json(&reply.body);
                    if (self.selected_midi_project_id.is_empty()
                        || !self.midi_projects.iter().any(|p| p.id == self.selected_midi_project_id))
                        && !self.midi_projects.is_empty()
                    {
                        self.selected_midi_project_id = self.midi_projects[0].id.clone();
                    }
                }
                if matches!(
                    label.as_str(),
                    "midi_create" | "midi_save" | "midi_edit" | "midi_undo" | "midi_redo" | "midi_import_mid"
                ) && reply.http_status < 400
                {
                    if let Some(proj) = crate::midi_studio::parse_midi_project_json(&reply.body) {
                        self.selected_midi_project_id = proj.id.clone();
                        self.midi_cached_audio_fingerprint = None;
                        if label == "midi_undo" {
                            self.midi_status_banner = format!("已撤回编曲（剩余可撤回 {} 步）", proj.undo_count);
                        } else if label == "midi_redo" {
                            self.midi_status_banner = format!("已恢复编曲（剩余可恢复 {} 步）", proj.redo_count);
                        } else if label == "midi_import_mid" {
                            self.midi_status_banner = format!("已导入标准 MIDI 工程「{}」", proj.name);
                        } else if label == "midi_create" {
                            self.midi_status_banner = format!("已创建编曲工程「{}」", proj.name);
                        }
                        if let Some(existing) = self.midi_projects.iter_mut().find(|p| p.id == proj.id) {
                            *existing = proj;
                        } else {
                            self.midi_projects.insert(0, proj);
                        }
                    }
                }
                if label == "midi_delete" && reply.http_status < 400 {
                    self.audio_engine.stop_clip();
                    self.selected_midi_project_id.clear();
                    self.midi_cached_audio_fingerprint = None;
                    self.midi_status_banner = "编曲工程已删除".to_owned();
                    self.queue(Section::Midi, "midi_projects", ApiCall::MidiProjects);
                }
                if label == "midi_export_mid" && reply.http_status < 400 {
                    self.midi_status_banner = "已导出标准 .mid 文件".to_owned();
                }
                if label == "midi_render_wav" {
                    self.midi_rendering = false;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        if let Some(b64) = data.get("wavBase64").and_then(Value::as_str) {
                            if let Some(wav_bytes) = decode_base64_standard(b64) {
                                let play_req = self.midi_pending_play.take();
                                let clip_id = play_req
                                    .as_ref()
                                    .map(|(pid, _, _)| format!("midi:{pid}"))
                                    .unwrap_or_else(|| format!("midi:{}", self.selected_midi_project_id));
                                match self.audio_engine.load_clip_wav(&clip_id, &wav_bytes) {
                                    Ok(dur_ms) => {
                                        if let Some(cur) = self.midi_projects.iter().find(|p| p.id == self.selected_midi_project_id) {
                                            self.midi_cached_audio_fingerprint = Some(format!("{}:{}", cur.id, cur.updated_at));
                                        }
                                        if let Some((_, start_ms, loop_range)) = play_req {
                                            self.audio_engine.play_clip(&clip_id, start_ms, 0.95, loop_range);
                                        }
                                        self.midi_status_banner = format!("立体声合成器渲染就绪（{:.1} 秒）", dur_ms as f32 / 1000.0);
                                    }
                                    Err(err) => {
                                        self.midi_status_banner = format!("音频解码失败：{err}");
                                    }
                                }
                            }
                        }
                    } else {
                        self.midi_pending_play = None;
                        self.midi_status_banner = "MIDI 音频渲染失败，请检查 Core 连接".to_owned();
                    }
                }
                if label == "midi_send_to_video" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    if let Some(vp) = data.get("videoProject").and_then(crate::video_studio::parse_project_json) {
                        let vid = vp.id.clone();
                        let beats: Vec<u64> = data
                            .get("beatMarkersMs")
                            .and_then(Value::as_array)
                            .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
                            .unwrap_or_default();
                        if !beats.is_empty() {
                            self.midi_beat_markers_by_video.insert(vid.clone(), beats);
                        }
                        self.selected_project_id = vid;
                        if let Some(existing) = self.video_project_views.iter_mut().find(|p| p.id == vp.id) {
                            *existing = vp;
                        } else {
                            self.video_project_views.insert(0, vp);
                        }
                    }
                    self.midi_status_banner = "原创配乐已渲染 WAV 并直通视频工坊 A1 音轨".to_owned();
                }
                if label == "profile_test" {
                    self.channel_testing = false;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        let reachable = data.get("reachable").and_then(Value::as_bool).unwrap_or(false);
                        let http_status = data.get("status").and_then(Value::as_u64).map(|v| v as u16);
                        let latency_ms = data.get("latencyMs").and_then(Value::as_u64).unwrap_or(0);
                        let detail = data
                            .get("detail")
                            .and_then(Value::as_str)
                            .unwrap_or(if reachable { "接口响应正常" } else { "连接未通过" })
                            .to_owned();
                        self.channel_test_result = Some((reachable, http_status, latency_ms, detail));
                    } else {
                        self.channel_test_result = Some((
                            false,
                            Some(reply.http_status),
                            0,
                            "连通性探测失败，请检查配对码与渠道配置".to_owned(),
                        ));
                    }
                }
                if label == "gallery_import_png" {
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        let job_id = data.get("jobId").and_then(Value::as_str).unwrap_or_default().to_owned();
                        let asset_id = data.get("assetId").and_then(Value::as_str).unwrap_or_default().to_owned();
                        self.queue_gallery_refresh();
                        if self.design_board_send_to_video && !job_id.is_empty() && !asset_id.is_empty() {
                            self.design_board_send_to_video = false;
                            if self.selected_project_id.is_empty() {
                                self.queue(
                                    Section::Video,
                                    "video_create",
                                    ApiCall::VideoCreateExt {
                                        name: "设计画板成片".to_owned(),
                                        width: 1280,
                                        height: 720,
                                        fps: 30,
                                    },
                                );
                                self.design_board.status_note = "已收录图库并新建视频工程，正在切往视频工坊…".to_owned();
                            } else {
                                self.queue(
                                    Section::Video,
                                    "video_attach_gallery",
                                    ApiCall::VideoAttachGallery {
                                        project_id: self.selected_project_id.clone(),
                                        job_id,
                                        asset_id,
                                        duration_ms: 4000,
                                        ken_burns: "zoom-in".to_owned(),
                                    },
                                );
                                self.video_status_banner = "设计画板画面已送入视频时间线".to_owned();
                            }
                            self.go_to(Section::Video);
                        } else {
                            self.design_board_send_to_video = false;
                            self.design_board.status_note = "已成功将设计画板导出并收录进作品图库".to_owned();
                        }
                    } else {
                        self.design_board_send_to_video = false;
                        self.design_board.status_note = "收录作品图库失败，请检查 Core 连接".to_owned();
                    }
                }
                if label == "storyboard_list" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    let list_val = data.get("storyboards").unwrap_or(data);
                    if let Ok(projects) = serde_json::from_value::<Vec<crate::storyboard_studio::StoryboardProject>>(list_val.clone()) {
                        self.storyboard_studio.sync_projects(projects);
                    }
                    self.storyboard_studio.busy = false;
                }
                if matches!(label.as_str(), "storyboard_create" | "storyboard_update" | "storyboard_bind") {
                    self.storyboard_studio.busy = false;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        if let Ok(proj) = serde_json::from_value::<crate::storyboard_studio::StoryboardProject>(data.clone()) {
                            self.storyboard_studio.apply_saved(proj);
                            self.storyboard_studio.status_banner = match label.as_str() {
                                "storyboard_create" => "已智能拆镜生成分镜脚本".to_owned(),
                                "storyboard_bind" => "分镜已成功绑定图库素材".to_owned(),
                                _ => "分镜脚本修改已保存".to_owned(),
                            };
                        }
                    } else {
                        self.storyboard_studio.status_banner = "分镜操作失败，请检查输入与 Core 状态".to_owned();
                    }
                }
                if label == "storyboard_delete" {
                    self.storyboard_studio.busy = false;
                    if reply.http_status < 400 {
                        self.storyboard_studio.status_banner = "分镜工程已删除".to_owned();
                        self.queue(Section::Storyboard, "storyboard_list", ApiCall::StoryboardList);
                    }
                }
                if label == "storyboard_assemble" {
                    self.storyboard_studio.busy = false;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        if let Some(sb_val) = data.get("storyboard") {
                            if let Ok(sb) = serde_json::from_value::<crate::storyboard_studio::StoryboardProject>(sb_val.clone()) {
                                self.storyboard_studio.apply_saved(sb);
                            }
                        }
                        if let Some(vid) = data.get("videoProjectId").and_then(Value::as_str) {
                            let beats: Vec<u64> = data
                                .get("beatMarkersMs")
                                .and_then(Value::as_array)
                                .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
                                .unwrap_or_default();
                            if !beats.is_empty() {
                                self.midi_beat_markers_by_video.insert(vid.to_owned(), beats);
                            }
                            self.selected_project_id = vid.to_owned();
                            self.video_status_banner = "导演分镜已一键装配完成（含片段、字幕与原创配乐）".to_owned();
                            self.go_to(Section::Video);
                        }
                    } else {
                        self.storyboard_studio.status_banner = "一键装配失败，请确认图库或视频服务已就绪".to_owned();
                    }
                }
                if label == "agent_activity" && reply.http_status < 400 {
                    let data = api::response_data(&reply);
                    let latest_seq = data.get("latestSeq").and_then(Value::as_u64).unwrap_or(self.agent_drawer.latest_seq);
                    if let Some(arr) = data.get("entries") {
                        if let Ok(entries) = serde_json::from_value::<Vec<crate::agent_drawer::AgentActivityEntry>>(arr.clone()) {
                            self.agent_drawer.ingest_entries(latest_seq, entries);
                        }
                    }
                }
                if label == "agent_activity_clear" && reply.http_status < 400 {
                    self.agent_drawer.entries.clear();
                    self.agent_drawer.unread_count = 0;
                }
                if label == "video_audio_wav" {
                    self.video_audio_loading_media_id = None;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        if let (Some(media_id), Some(b64)) = (
                            data.get("mediaId").and_then(Value::as_str),
                            data.get("wavBase64").and_then(Value::as_str),
                        ) {
                            if let Some(wav_bytes) = decode_base64_standard(b64) {
                                let clip_key = format!("video_audio:{media_id}");
                                if self.audio_engine.load_clip_wav(&clip_key, &wav_bytes).is_ok() {
                                    self.video_audio_loaded_media_id = Some(media_id.to_owned());
                                }
                            }
                        }
                    }
                }
                if label == "video_attach_pip" && reply.http_status < 400 {
                    if let Some(vp) = crate::video_studio::parse_project_json(api::response_data(&reply)) {
                        if let Some(existing) = self.video_project_views.iter_mut().find(|p| p.id == vp.id) {
                            *existing = vp;
                        }
                    }
                    self.video_status_banner = "已挂载 V2 画中画贴纸片段".to_owned();
                    self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                }
                if label == "video_export_srt" {
                    let target = self.video_srt_export_target.take();
                    if reply.http_status < 400 {
                        let srt = api::response_data(&reply)
                            .get("srt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        self.video_studio.srt_draft = srt.clone();
                        if let Some(path) = target {
                            match std::fs::write(&path, srt.as_bytes()) {
                                Ok(_) => {
                                    self.video_studio.tts_status =
                                        format!("已导出 SRT 字幕至 {}", path.display());
                                }
                                Err(err) => {
                                    self.video_studio.tts_status = format!("写入 SRT 文件失败：{err}");
                                }
                            }
                        }
                    } else {
                        self.video_studio.tts_status = "导出 SRT 字幕失败".to_owned();
                    }
                }
                if label == "video_tts_voices" {
                    self.video_studio.tts_busy = false;
                    if reply.http_status < 400 {
                        let voices_val = api::response_data(&reply)
                            .get("voices")
                            .cloned()
                            .unwrap_or(Value::Array(Vec::new()));
                        if let Ok(voices) =
                            serde_json::from_value::<Vec<crate::video_studio::TtsVoiceInfo>>(voices_val)
                        {
                            let count = voices.len();
                            if self.video_studio.tts_voice_id.trim().is_empty() {
                                if let Some(first) = voices.first() {
                                    self.video_studio.tts_voice_id = first.id.clone();
                                }
                            }
                            self.video_studio.tts_voices = voices;
                            self.video_studio.tts_status = format!("已拉取 {count} 个可用音色");
                        }
                    } else {
                        self.video_studio.tts_status = "拉取音色失败，请检查端点地址与密钥".to_owned();
                    }
                }
                if label == "video_tts_voiceover" {
                    self.video_studio.tts_busy = false;
                    if reply.http_status < 400 {
                        let data = api::response_data(&reply);
                        if let Some(vp) = data.get("project").and_then(crate::video_studio::parse_project_json) {
                            if let Some(existing) = self.video_project_views.iter_mut().find(|p| p.id == vp.id) {
                                *existing = vp;
                            }
                        }
                        let dur_s = data.get("durationMs").and_then(Value::as_u64).unwrap_or(0) as f32 / 1000.0;
                        let subs = data.get("subtitleCount").and_then(Value::as_u64).unwrap_or(0);
                        self.video_studio.tts_status =
                            format!("AI 配音已入轨（{dur_s:.1} 秒，自动生成 {subs} 条字幕）");
                        self.video_status_banner = self.video_studio.tts_status.clone();
                        self.video_audio_loaded_media_id = None;
                        self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                    } else {
                        let msg = reply
                            .body
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("配音合成失败，请检查 TTS 端点与音色参数");
                        self.video_studio.tts_status = msg.to_owned();
                    }
                }
                if reply.http_status >= 400 || tone == ERR {
                    if label == "profile_save" {
                        self.sync_draft_on_profiles_refresh = false;
                        self.last_saved_profile_id = None;
                        if let Some((_, credential)) = self.pending_credential_save.take() {
                            if self.provider_credential.trim().is_empty() {
                                self.provider_credential = credential.to_string();
                            }
                            self.save_status = "渠道信息保存失败，密钥尚未写入（已为你保留在输入框中）".to_owned();
                        } else {
                            self.save_status = "渠道信息保存失败，请查看下方错误详情".to_owned();
                        }
                    } else if label == "provider_credential_save" {
                        self.save_status = "服务商密钥写入失败，请查看下方错误详情".to_owned();
                    }
                }
                if reply.http_status < 400 && tone != ERR {
                    match label.as_str() {
                        "profile_save" => {
                            let saved_id = api::response_data(&reply)
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned)
                                .or_else(|| self.last_saved_profile_id.clone())
                                .unwrap_or_else(|| self.profile_draft.id.trim().to_owned());
                            if !saved_id.is_empty() {
                                self.selected_profile_id = saved_id.clone();
                                self.last_saved_profile_id = Some(saved_id.clone());
                            }
                            self.sync_draft_on_profiles_refresh = true;
                            let pending_matches = self
                                .pending_credential_save
                                .as_ref()
                                .is_some_and(|(cred_id, _)| cred_id == &saved_id || saved_id.is_empty());
                            if pending_matches {
                                if let Some((cred_id, credential)) = self.pending_credential_save.take() {
                                    self.save_status = "渠道信息已自动完善并保存，正在写入密钥…".to_owned();
                                    self.last_saved_profile_id = Some(cred_id.clone());
                                    self.selected_profile_id = cred_id.clone();
                                    self.queue(
                                        Section::Profiles,
                                        "provider_credential_save",
                                        ApiCall::SaveProfileCredential {
                                            id: cred_id,
                                            credential,
                                        },
                                    );
                                }
                            } else {
                                self.save_status = "渠道信息已自动完善并保存".to_owned();
                            }
                            self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
                        }
                        "provider_credential_save" => {
                            self.save_status =
                                "密钥已写入 Core（存入系统凭据管理器，界面不回显）".to_owned();
                            self.sync_draft_on_profiles_refresh = true;
                            self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
                        }
                        "provider_credential_clear" => {
                            self.save_status = "密钥已清除".to_owned();
                            self.sync_draft_on_profiles_refresh = true;
                            self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
                        }
                        "video_create" | "video_edit" | "video_clip_attach" => {
                            self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                        }
                        _ => {}
                    }
                }
                if label == "health" {
                    let data = api::response_data(&reply);
                    if reply.http_status >= 400 || data.get("error").is_some() {
                        self.core_state = "Core 已连接，但当前不可用".to_owned();
                        self.core_tone = ERR;
                    } else if let Some(ready) = data.get("ready").and_then(Value::as_bool) {
                        // 从「没连上」到「就绪」：补拉首屏（只在真的变化时置位）。
                        if ready && !self.core_connected {
                            self.pending_first_paint = true;
                        }
                        self.core_connected = ready;
                        if let Some(dir) = data.get("dataDir").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            self.core_data_dir = Some(dir.to_owned());
                        }
                        if let Some(ver) = data.get("version").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            self.core_version = Some(ver.to_owned());
                        }
                        self.core_state = if ready {
                            match self.core_version.as_deref() {
                                Some(v) => format!("Core 已就绪 · v{v}"),
                                None => "Core 已就绪".to_owned(),
                            }
                        } else {
                            "Core 未就绪".to_owned()
                        };
                        self.core_tone = if ready { OK } else { WARN };
                    } else {
                        self.core_state = "Core 在线 · 就绪状态未知".to_owned();
                        self.core_tone = WARN;
                    }
                }
                if label.starts_with("inspiration") && reply.http_status < 400 {
                    if let Some((cases, categories)) = decode_inspiration(&reply.body) {
                        self.inspiration_categories = categories;
                        self.inspiration_cases = cases;
                        self.inspiration_loaded = true;
                    }
                }
                if label == "profiles" && reply.http_status < 400 {
                    if let Some(profiles) = decode_profiles(&reply.body) {
                        // ★ 保留本地未保存的草稿。原来这里是直接整体覆盖：
                        //   「加 3 个兼容渠道」刚 push 进本地 Vec 的草稿，
                        //   紧接着这次刷新会把它们冲掉，用户点了等于没点。
                        let drafts: Vec<Profile> = self
                            .profiles
                            .iter()
                            .filter(|existing| !profiles.iter().any(|saved| saved.id == existing.id))
                            .cloned()
                            .collect();
                        self.profiles = profiles;
                        self.profiles.extend(drafts);
                        if self.sync_draft_on_profiles_refresh {
                            let target_id = self
                                .last_saved_profile_id
                                .as_deref()
                                .filter(|id| !id.is_empty())
                                .unwrap_or(self.selected_profile_id.as_str())
                                .to_owned();
                            if let Some(profile) = self.profiles.iter().find(|p| p.id == target_id).cloned() {
                                self.selected_profile_id = profile.id.clone();
                                self.image_model = if !profile.model.trim().is_empty() {
                                    profile.model.clone()
                                } else {
                                    profile.models.keys().next().cloned().unwrap_or_default()
                                };
                                self.profile_draft = profile;
                                self.clear_profile_editor_caches();
                                self.reset_cloud_image_selections();
                                if self.pending_credential_save.is_none() {
                                    self.sync_draft_on_profiles_refresh = false;
                                    self.last_saved_profile_id = None;
                                }
                            }
                        } else if let Some(profile) = self.profiles.iter().find(|profile| profile.id == self.selected_profile_id) {
                            self.profile_draft.credential_configured = profile.credential_configured;
                        }
                        if self.selected_profile_id.is_empty() {
                            if let Some(profile) = self.profiles.first().cloned() {
                                self.selected_profile_id = profile.id.clone();
                                self.image_model = if !profile.model.trim().is_empty() {
                                    profile.model.clone()
                                } else {
                                    profile.models.keys().next().cloned().unwrap_or_default()
                                };
                                self.profile_draft = profile;
                                self.clear_profile_editor_caches();
                                self.reset_cloud_image_selections();
                            }
                        }
                    }
                }
                if label == "video_projects" && reply.http_status < 400 {
                    self.video_projects = reply.body.clone();
                    if self.selected_project_id.is_empty() {
                        if let Some((id, _)) = project_rows(&self.video_projects).first() {
                            self.selected_project_id = id.clone();
                        }
                    }
                }
                self.results.insert(
                    label,
                    ResultView {
                        tone,
                        status,
                        body: Some(reply.body),
                    },
                );
            }
        }
        let _ = result.section;
    }

    fn accept_job_receipt(&mut self, receipt: JobReceipt) {
        let job_id = receipt.job_id;
        let terminal = is_terminal_job_state(&receipt.state);
        if self.comfy_import_job_id.as_deref() == Some(job_id.as_str()) {
            let succeeded = matches!(receipt.state.to_ascii_lowercase().as_str(), "succeeded" | "completed");
            if let Some(result) = self.results.get_mut("comfy_import") {
                result.tone = if succeeded { OK } else if terminal { ERR } else { WARN };
                result.status = format!("导入任务{}", job_state_label(&receipt.state));
            }
            if terminal {
                self.comfy_import_in_flight = false;
                self.comfy_import_job_id = None;
            }
        }
        let job = self.jobs.entry(job_id.clone()).or_insert(JobProgress {
            state: receipt.state.clone(),
            next_poll: None,
            poll_in_flight: false,
        });
        job.state = receipt.state.clone();
        job.poll_in_flight = false;
        job.next_poll = (!terminal).then(|| Instant::now() + Duration::from_secs(1));
        let succeeded = matches!(receipt.state.to_ascii_lowercase().as_str(), "succeeded" | "completed");
        for artifact in receipt.artifacts {
            if artifact.asset_id.is_empty() {
                continue;
            }
            let key = format!("{job_id}:{}", artifact.asset_id);
            if self.requested_assets.insert(key) {
                self.queue(
                    Section::CloudImage,
                    &format!("asset_download:{job_id}:{}", artifact.asset_id),
                    ApiCall::DownloadAsset {
                        job_id: job_id.clone(),
                        asset_id: artifact.asset_id,
                    },
                );
            }
        }
        if terminal && succeeded {
            self.gallery_loading = true;
            self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
        }
    }

    fn active_profile(&self) -> Profile {
        self.profiles
            .iter()
            .find(|p| p.id == self.selected_profile_id)
            .cloned()
            .unwrap_or_else(|| self.profile_draft.clone())
    }

    fn profile_selector(&mut self, ui: &mut egui::Ui, id: &'static str) {
        // ★ 空渠道不是一个「下拉框里没有选项」的技术细节，而是用户第一次打开
        //   云端生图时**必然**遇到的第一个问题。这里必须说清「为什么空」和
        //   「下一步做什么」，否则他会以为软件坏了 —— 而那正是「云端生图不可用」
        //   最初被报出来的样子（其实只是没配渠道）。
        if self.profiles.is_empty() {
            ui.label(
                RichText::new("还没有渠道")
                    .size(12.0)
                    .color(theme::WARN),
            );
            ui.label(
                RichText::new("云端生图需要先配一个渠道：选服务商、填服务地址与模型、粘一次该家的 API Key。")
                    .size(11.0)
                    .color(MUTED),
            );
            if ui.button("去配置渠道").clicked() {
                self.selected = Section::Profiles;
            }
            return;
        }
        let selected = self
            .profiles
            .iter()
            .find(|p| p.id == self.selected_profile_id)
            .map(|p| format!("{} · {}", p.label, p.id))
            .unwrap_or_else(|| {
                if self.selected_profile_id.is_empty() {
                    "尚未加载渠道".to_owned()
                } else {
                    self.selected_profile_id.clone()
                }
            });
        let mut picked_profile: Option<Profile> = None;
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for profile in &self.profiles {
                    let label = format!("{} · {}", profile.label, profile.id);
                    if ui
                        .selectable_label(self.selected_profile_id == profile.id, label)
                        .clicked()
                    {
                        picked_profile = Some(profile.clone());
                    }
                }
                if self.profiles.is_empty() {
                    ui.label(RichText::new("请先从 Core 加载渠道").color(MUTED));
                }
            });
        if let Some(profile) = picked_profile {
            self.selected_profile_id = profile.id.clone();
            self.image_model = if !profile.model.trim().is_empty() {
                profile.model.clone()
            } else {
                profile.models.keys().next().cloned().unwrap_or_default()
            };
            self.reset_cloud_image_selections();
        }
    }

    fn ensure_brand_textures(&mut self, ctx: &egui::Context) {
        let load = |slot: &mut Option<egui::TextureHandle>, name: &str, img: Option<&brand::BrandImage>| {
            if slot.is_none() {
                *slot = img.map(|image| {
                    ctx.load_texture(
                        name,
                        egui::ColorImage::from_rgba_unmultiplied([image.width, image.height], &image.rgba),
                        egui::TextureOptions::LINEAR,
                    )
                });
            }
        };
        load(&mut self.brand_logo, "brand_logo", brand::logo());
        load(&mut self.moon_hero_tex, "moon_hero", brand::moon_hero());
        load(&mut self.moon_avatar_tex, "moon_avatar", brand::moon_avatar());
        load(&mut self.moon_empty_tex, "moon_empty", brand::moon_empty());
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context) {
        let bar_alpha = if self.selected == Section::Home { 148 } else { 188 };
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(15, 13, 40, bar_alpha))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(230, 226, 255, 28)))
                    .inner_margin(egui::Margin::symmetric(18, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(logo) = &self.brand_logo {
                        let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
                        ui.painter().image(
                            logo.id(),
                            logo_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        ui.add_space(7.0);
                    }
                    ui.label(RichText::new("创作台").strong().color(theme::INK).size(15.0));
                    ui.add_space(10.0);
                    let dot = if self.core_tone == OK { theme::OK } else if self.core_tone == ERR { theme::ERR } else { theme::WARN };
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, dot);
                    ui.label(RichText::new(&self.core_state).color(theme::DIM).size(12.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ghost = |ui: &mut egui::Ui, label: &str| {
                            ui.add(egui::Button::new(RichText::new(label).size(theme::text::MICRO).color(theme::DIM))
                                .corner_radius(egui::CornerRadius::same(8))
                                .fill(Color32::from_rgba_unmultiplied(236, 232, 255, 16))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(236, 232, 255, 30))))
                        };
                        if ghost(ui, "刷新").clicked() { self.refresh_all(); }
                        ui.add_space(6.0);
                        crate::agent_drawer::draw_agent_drawer_toggle_pill(ui, &mut self.agent_drawer);
                        ui.add_space(6.0);
                        let conn_label = if self.show_connection { "收起连接" } else { "连接设置" };
                        if ghost(ui, conn_label).clicked() { self.show_connection = !self.show_connection; }
                        ui.add_space(6.0);
                        let mode_label = match self.darkroom_override {
                            None => "双境自动",
                            Some(true) => "玄青暗房",
                            Some(false) => "月下书房",
                        };
                        if ghost(ui, mode_label)
                            .on_hover_text("切换背景境象：自动（首页月影/工作区暗房）→ 锁定玄青暗房 → 锁定月下书房")
                            .clicked()
                        {
                            self.darkroom_override = match self.darkroom_override {
                                None => Some(true),
                                Some(true) => Some(false),
                                Some(false) => None,
                            };
                        }
                    });
                });
                if self.show_connection {
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Core 地址").color(theme::FAINT).size(12.0));
                        ui.add_sized(
                            [238.0, 26.0],
                            egui::TextEdit::singleline(&mut self.api_origin).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("http://127.0.0.1:47321"),
                        );
                        ui.add_space(6.0);
                        ui.label(RichText::new("配对码").color(theme::FAINT).size(12.0));
                        let token_field = egui::TextEdit::singleline(&mut self.pairing_token).background_color(theme::GLASS_LO).text_color(TEXT)
                            .password(true)
                            .hint_text("仅保存在内存")
                            .desired_width(180.0);
                        if ui.add(token_field).changed() {
                            self.credentials.set(&self.pairing_token);
                        }
                        if ui.small_button("清空").clicked() {
                            self.pairing_token.zeroize();
                            self.credentials.set("");
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("挂载数据目录 (dataDir)").color(theme::FAINT).size(12.0));
                        match self.core_data_dir.as_deref() {
                            Some(dir) => {
                                ui.label(RichText::new(dir).monospace().color(OK).size(12.0));
                                if ui.small_button("复制路径").clicked() {
                                    ui.ctx().copy_text(dir.to_owned());
                                }
                            }
                            None => {
                                ui.label(
                                    RichText::new("等待 Core /health 同步挂载路径…")
                                        .color(WARN)
                                        .size(12.0),
                                );
                            }
                        }
                    });
                }
            });
    }

    fn draw_navigation(&mut self, ctx: &egui::Context) {
        let nav_alpha = if self.selected == Section::Home { 116 } else { 172 };
        egui::SidePanel::left("navigation")
            .resizable(false)
            .exact_width(204.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(15, 13, 40, nav_alpha))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(230, 226, 255, 24)))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("工作台").size(11.0).strong().color(theme::FAINT));
                    ui.add_space(4.0);
                    let (star_r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    theme::sparkle(ui.painter(), star_r.center(), 4.0, theme::LAVENDER);
                });
                ui.add_space(10.0);
                // 第一遍：先分配全部导航入口的精确矩形，锁定当前选中项的 target_rect
                let mut nav_slots: Vec<(usize, Section, egui::Rect, egui::Response)> =
                    Vec::with_capacity(Section::ALL.len());
                let mut selected_rect: Option<egui::Rect> = None;
                for (index, section) in Section::ALL.iter().enumerate() {
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::new(176.0, 40.0), egui::Sense::click());
                    if self.selected == *section {
                        selected_rect = Some(rect);
                    }
                    nav_slots.push((index, *section, rect, response));
                    ui.add_space(3.0);
                }

                // 第二遍底层：先在文字与图标底层绘制平滑滑行的月光玻璃胶囊与星辉尾迹
                let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.08);
                if let Some(target_rect) = selected_rect {
                    self.nav_last_target_rect = Some(target_rect);
                    self.nav_rail_spring
                        .paint_rail_capsule(ui.painter(), target_rect, dt, ctx);
                }

                // 第三遍顶层：绘制非选中悬停微光、矢量图标与标题文字，确保胶囊始终位于文字底层
                let mut nav_clicked: Option<Section> = None;
                for (index, section, rect, response) in nav_slots {
                    let selected = self.selected == section;
                    let hovered = response.hovered();
                    let painter = ui.painter();
                    let radius = egui::CornerRadius::same(theme::RADIUS_SMALL);
                    let hov = theme::hover_progress(ui.ctx(), ("nav_hover", index), hovered);
                    if !selected && hov > 0.01 {
                        let alpha = (20.0 * hov) as u8;
                        painter.rect_filled(
                            rect,
                            radius,
                            Color32::from_rgba_unmultiplied(238, 234, 255, alpha),
                        );
                    }
                    let icon_idx = section.icon_index();
                    let tint = if selected {
                        theme::ENTRY_TINTS[icon_idx.min(theme::ENTRY_TINTS.len() - 1)]
                    } else if hov > 0.05 {
                        Color32::from_rgba_unmultiplied(216, 212, 246, (170.0 + 70.0 * hov) as u8)
                    } else {
                        theme::FAINT
                    };
                    theme::glyph(
                        painter,
                        egui::pos2(rect.left() + 18.0, rect.center().y),
                        icon_idx as u8,
                        tint,
                    );
                    painter.text(
                        egui::pos2(rect.left() + 36.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        section.title(),
                        egui::FontId::proportional(theme::text::BODY),
                        if selected { theme::INK } else { theme::DIM },
                    );
                    if hovered {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if response.clicked() {
                        nav_clicked = Some(section);
                    }
                }
                if let Some(target) = nav_clicked {
                    self.go_to(target);
                }
                let mut job_rows: Vec<(String, String, bool, bool)> = self
                    .jobs
                    .iter()
                    .map(|(id, job)| {
                        (
                            id.clone(),
                            job.state.clone(),
                            job.poll_in_flight,
                            job.next_poll.is_some(),
                        )
                    })
                    .collect();
                job_rows.sort_by(|a, b| a.0.cmp(&b.0));
                if !self.core_connected || !job_rows.is_empty() {
                    ui.add_space(16.0);
                    ui.separator();
                    if !self.core_connected {
                        ui.label(RichText::new(&self.core_state).size(11.5).color(self.core_tone));
                    }
                    if !job_rows.is_empty() {
                        ui.add_space(8.0);
                        ui.label(RichText::new("图片任务").size(11.0).strong().color(MUTED));
                        for (job_id, state, poll_in_flight, scheduled) in job_rows {
                            let short_id: String = job_id.chars().take(8).collect();
                            ui.label(RichText::new(format!("{} · {short_id}", job_state_label(&state))).monospace().small().color(if is_terminal_job_state(&state) { OK } else { WARN }));
                            if !is_terminal_job_state(&state)
                                && !poll_in_flight
                                && !scheduled
                                && ui.small_button("立即查询").clicked()
                            {
                                if let Some(job) = self.jobs.get_mut(&job_id) {
                                    job.poll_in_flight = true;
                                    job.next_poll = None;
                                }
                                self.queue(
                                    Section::CloudImage,
                                    &format!("job_status:{job_id}"),
                                    ApiCall::JobStatus { job_id },
                                );
                            }
                        }
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    if self.font_status.starts_with("未找到") {
                        ui.label(
                            RichText::new("中文字体缺失，界面可能显示为方框")
                                .small()
                                .color(WARN),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(RichText::new("在梦与现实的缝隙，收藏星光").size(theme::text::MICRO).color(theme::FAINT));
                    ui.label(RichText::new("In the dream, we meet again.").italics().size(theme::text::CAPTION).color(theme::DIM));
                });
            });
    }

    fn draw_content(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        // 统一捕获 go_to() 与所有页面内直切 self.selected 的切页事件，触发 200ms 柔光叠化过渡
        if self.last_rendered_section != self.selected {
            self.page_transition.trigger(now);
            self.last_rendered_section = self.selected;
            if self.selected == Section::Video {
                self.sync_active_video_preview();
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(24, 18)))
            .show(ctx, |ui| {
                let content_rect = ui.max_rect();
                if self.selected == Section::RigStudio {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(self.selected.title()).size(theme::text::DISPLAY).color(TEXT));
                                let (star, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), egui::Sense::hover());
                                theme::sparkle(ui.painter(), star.center() + Vec2::new(0.0, 2.0), 7.0, theme::LAVENDER);
                            });
                            ui.add_space(2.0);
                            ui.label(RichText::new(self.selected.subtitle()).size(theme::text::CAPTION).color(FAINT));
                        });
                    });
                    ui.add_space(theme::space::M);
                    self.draw_rig_studio(ui);
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.selected != Section::Home {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(self.selected.title()).size(theme::text::DISPLAY).color(TEXT));
                                            let (star, _) = ui.allocate_exact_size(Vec2::new(18.0, 18.0), egui::Sense::hover());
                                            theme::sparkle(ui.painter(), star.center() + Vec2::new(0.0, 2.0), 7.0, theme::LAVENDER);
                                        });
                                        ui.add_space(2.0);
                                        ui.label(RichText::new(self.selected.subtitle()).size(theme::text::CAPTION).color(FAINT));
                                    });
                                });
                                ui.add_space(theme::space::M);
                            }
                            match self.selected {
                                Section::Home => self.draw_home(ui),
                                Section::Gallery => self.draw_gallery(ui),
                                Section::CloudImage => self.draw_cloud_image(ui),
                                Section::Canvas => self.draw_design_board_page(ui),
                                Section::Storyboard => self.draw_storyboard(ui),
                                Section::Video => self.draw_video(ui),
                                Section::Midi => self.draw_midi(ui),
                                Section::RigStudio => {}
                                Section::PromptWorkbench => self.draw_prompt_workbench(ui),
                                Section::ComfyUi => self.draw_comfy(ui),
                                Section::Profiles => self.draw_profiles(ui),
                            }
                        });
                }
                // 若内容区内部交互当帧触发了切页，立刻起幕避免下一帧硬闪
                if self.last_rendered_section != self.selected {
                    self.page_transition.trigger(now);
                    self.last_rendered_section = self.selected;
                }
                let overlay_painter = ui.painter().with_clip_rect(content_rect);
                self.page_transition
                    .paint_if_active(&overlay_painter, content_rect, now, ctx);
            });
    }

    fn draw_home(&mut self, ui: &mut egui::Ui) {
        if self.core_tone == ERR {
            theme::glass_card()
                .stroke(Stroke::new(1.0_f32, WARN))
                .show(ui, |ui| {
                    ui.label(RichText::new("Core 尚未连接。请在与此程序相同的目录中运行 run-studio-server.cmd（或 start-studio.ps1）启动 Core。桌面端不会自动启动或管理 Core 的生命周期 —— 那是刻意的：GUI 崩掉不该把正在出图的任务一起带走。").color(TEXT));
                });
            ui.add_space(theme::space::M);
        }

        let total_w = ui.available_width().max(320.0);
        let wide = total_w >= 960.0;
        let left_w = if wide { (total_w * 0.35).clamp(280.0, 500.0) } else { 0.0 };
        let right_w = if wide { (total_w - left_w - 22.0).max(520.0) } else { total_w };

        // 待延迟执行的作品动作
        let mut open_clicked = false;
        let mut save_clicked = false;
        let mut copy_prompt_clicked = false;
        let mut regenerate_clicked = false;
        let mut retry_clicked = false;
        let mut pick_recent: Option<usize> = None;
        let mut nav_target: Option<Section> = None;

        ui.horizontal_top(|ui| {
            // ── 左半：Moonlight 视觉呼吸窗（让背后的少女、月亮拱门与蝴蝶自然透出）──
            if wide {
                let stage_h = (ui.available_height()).clamp(620.0, 920.0);
                let (stage_rect, _) = ui.allocate_exact_size(Vec2::new(left_w, stage_h), egui::Sense::hover());
                // 只在底部留一枚极轻薄的玻璃小铭牌，绝不遮挡人物主体
                let cap_rect = egui::Rect::from_min_max(
                    egui::pos2(stage_rect.left(), stage_rect.bottom() - 78.0),
                    egui::pos2((stage_rect.left() + 256.0).min(stage_rect.right() - 16.0), stage_rect.bottom()),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(cap_rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                theme::glass_card()
                    .fill(Color32::from_rgba_unmultiplied(22, 20, 56, 132))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(&mut child, |ui| {
                        ui.horizontal(|ui| {
                            let (star_r, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
                            theme::sparkle(ui.painter(), star_r.center(), 5.0, theme::LAVENDER);
                            ui.label(RichText::new("Moonlight Studio").size(theme::text::CAPTION).strong().color(theme::INK));
                        });
                        ui.add_space(3.0);
                        ui.label(RichText::new("云端生图、无限图库与提示词工坊").size(theme::text::MICRO).color(theme::DIM));
                    });
                ui.add_space(22.0);
            }

            // ── 右半：参考图黄金网格（时钟 Welcome → 名片卡 → 双栏创作卡片 → Quick Links）──
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.set_max_width(right_w);

                // 1. 顶部实时本地时钟 + Welcome ✦
                let (time_str, date_str) = local_clock_strings();
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&time_str).size(38.0).color(theme::INK));
                            ui.add_space(4.0);
                            let (star_r, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                            theme::sparkle(ui.painter(), star_r.center() - Vec2::new(0.0, 6.0), 7.5, Color32::WHITE);
                        });
                        ui.label(RichText::new(&date_str).size(theme::text::CAPTION).color(theme::DIM));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (star_r, _) = ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                        theme::sparkle(ui.painter(), star_r.center(), 8.0, theme::LAVENDER);
                        ui.add_space(4.0);
                        ui.label(RichText::new("Welcome").italics().size(30.0).color(theme::DIM));
                    });
                });
                ui.add_space(theme::space::M);

                // 2. Moonlight 主名片卡（圆头像 + 星环 + 诗句 + 真实统计徽章，与下方左右对齐）
                theme::glass_raised()
                    .fill(Color32::from_rgba_unmultiplied(64, 60, 118, 124))
                    .inner_margin(egui::Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_min_width((right_w - 42.0).max(200.0));
                        ui.horizontal(|ui| {
                            let avatar_size = 84.0;
                            let (av_rect, _) = ui.allocate_exact_size(Vec2::splat(avatar_size), egui::Sense::hover());
                            let painter = ui.painter();
                            painter.circle_filled(av_rect.center(), avatar_size * 0.5 + 3.0, Color32::from_rgba_unmultiplied(185, 164, 245, 42));
                            if let Some(av) = &self.moon_avatar_tex {
                                painter.image(
                                    av.id(),
                                    av_rect,
                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            }
                            painter.circle_stroke(av_rect.center(), avatar_size * 0.5, Stroke::new(1.8_f32, Color32::from_rgba_unmultiplied(238, 232, 255, 180)));
                            theme::sparkle(painter, egui::pos2(av_rect.right() - 8.0, av_rect.top() + 8.0), 6.0, Color32::WHITE);

                            ui.add_space(18.0);
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Moonlight").size(20.0).strong().color(theme::INK));
                                    ui.add_space(6.0);
                                    let (s_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                                    theme::sparkle(ui.painter(), s_rect.center(), 6.5, theme::ACCENT);
                                });
                                ui.add_space(2.0);
                                ui.label(RichText::new("在梦与现实的缝隙，收藏星光").size(theme::text::CAPTION).color(theme::DIM));
                                ui.add_space(10.0);

                                let works_count = self.gallery_total.max(self.gallery_items.len());
                                let fav_count = self.gallery_items.iter().filter(|e| e.item.favorite).count();
                                let profile_count = self.profiles.len();
                                let stat_pill = |ui: &mut egui::Ui, value: usize, caption: &str| {
                                    let text = format!("{value}  {caption}");
                                    theme::pill_button(ui, &text, false, Vec2::new(88.0, 32.0))
                                };
                                ui.horizontal_wrapped(|ui| {
                                    if stat_pill(ui, works_count, "作品").clicked() {
                                        nav_target = Some(Section::Gallery);
                                    }
                                    if stat_pill(ui, fav_count, "收藏").clicked() {
                                        self.gallery_favorite_only = true;
                                        nav_target = Some(Section::Gallery);
                                    }
                                    if stat_pill(ui, profile_count, "渠道").clicked() {
                                        nav_target = Some(Section::Profiles);
                                    }
                                });
                            });
                        });
                    });
                ui.add_space(theme::space::M);

                // 3. 中部双栏卡片行：左「最近作品橱窗」+ 右「工作台脉搏」
                let half_gap = 14.0;
                let col_w = ((right_w - half_gap) * 0.5).max(240.0);
                let has_works = !self.gallery_items.is_empty();
                let card_h = 264.0;

                ui.horizontal_top(|ui| {
                    // 左卡：最近作品橱窗
                    ui.allocate_ui_with_layout(Vec2::new(col_w, card_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        theme::glass_card()
                            .fill(Color32::from_rgba_unmultiplied(44, 42, 92, 134))
                            .show(ui, |ui| {
                                ui.set_min_height(card_h - 32.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("最近作品").size(theme::text::SUBTITLE).strong().color(theme::INK));
                                    let (sr, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                                    theme::sparkle(ui.painter(), sr.center(), 4.5, theme::LAVENDER);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let can_bundle = !self.gallery_loading && has_works;
                                        if ui.add_enabled(can_bundle, egui::Button::new(RichText::new("打包").size(theme::text::MICRO))).clicked() {
                                            let ids: Vec<String> = self.gallery_items.iter().map(|e| format!("{}:{}", e.item.job_id, e.item.asset_id)).collect();
                                            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                                            if let Some(dest) = rfd::FileDialog::new().add_filter("ZIP 压缩包", &["zip"]).set_file_name(format!("studio-gallery-{stamp}.zip")).save_file() {
                                                self.queue(Section::Home, "gallery_zip", ApiCall::GalleryZip { asset_ids: ids, destination: dest });
                                            }
                                        }
                                        if ui.add_enabled(!self.gallery_loading, egui::Button::new(RichText::new("刷新").size(theme::text::MICRO))).clicked() {
                                            self.gallery_loading = true;
                                            self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
                                        }
                                    });
                                });
                                ui.add_space(8.0);

                                if let Some(entry_data) = self.gallery_items.get(self.gallery_selected).map(|e| {
                                    (e.item.clone(), e.texture.clone(), e.thumbnail_loading)
                                }) {
                                    let (entry_item, entry_texture, entry_loading) = entry_data;
                                    ui.horizontal_top(|ui| {
                                        let thumb_sz = Vec2::splat(94.0);
                                        let (t_rect, t_resp) = ui.allocate_exact_size(thumb_sz, egui::Sense::click());
                                        if let Some(tex) = &entry_texture {
                                            let src = tex.size_vec2();
                                            let s_aspect = src.x / src.y.max(1.0);
                                            let uv = if s_aspect > 1.0 {
                                                let c = 1.0 / s_aspect;
                                                egui::Rect::from_min_max(egui::pos2((1.0 - c) * 0.5, 0.0), egui::pos2((1.0 + c) * 0.5, 1.0))
                                            } else {
                                                let c = s_aspect;
                                                egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - c) * 0.5), egui::pos2(1.0, (1.0 + c) * 0.5))
                                            };
                                            theme::paint_rounded_image(ui.painter(), tex.id(), t_rect, uv, theme::RADIUS_SMALL, theme::GLASS_LO);
                                        } else {
                                            ui.painter().rect_filled(t_rect, egui::CornerRadius::same(theme::RADIUS_SMALL), theme::GLASS_LO);
                                            ui.painter().text(t_rect.center(), egui::Align2::CENTER_CENTER, "加载中", egui::FontId::proportional(theme::text::MICRO), theme::FAINT);
                                        }
                                        ui.painter().rect_stroke(t_rect, egui::CornerRadius::same(theme::RADIUS_SMALL), Stroke::new(1.0_f32, theme::EDGE), egui::StrokeKind::Inside);
                                        if t_resp.clicked() { nav_target = Some(Section::Gallery); }

                                        ui.add_space(8.0);
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(media_type_label(&entry_item.media_type)).size(theme::text::BODY).strong().color(theme::INK));
                                            let dim = match (entry_item.width, entry_item.height) {
                                                (Some(w), Some(h)) => format!("{w} × {h}"),
                                                _ => "尺寸未知".to_owned(),
                                            };
                                            ui.label(RichText::new(format!("{dim} · {}", gallery_created_at(&entry_item.created_at))).size(theme::text::MICRO).color(theme::FAINT));
                                            if let Some(prompt) = entry_item.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
                                                ui.add_space(4.0);
                                                ui.label(RichText::new(truncate_chars(prompt, 36)).size(theme::text::MICRO).color(theme::DIM));
                                            }
                                            ui.add_space(6.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                                if ui.small_button("打开").clicked() { open_clicked = true; }
                                                if ui.small_button("另存").clicked() { save_clicked = true; }
                                                if ui.small_button("复制词").clicked() { copy_prompt_clicked = true; }
                                                if ui.small_button("再画").clicked() { regenerate_clicked = true; }
                                                if entry_texture.is_none() && !entry_loading && !self.gallery_loading {
                                                    if ui.small_button("重试").clicked() { retry_clicked = true; }
                                                }
                                            });
                                        });
                                    });
                                    ui.add_space(10.0);
                                    // 底部 40px 缩略图条：切选绝不销毁其它缩略图纹理！
                                    ui.horizontal(|ui| {
                                        for (index, item) in self.gallery_items.iter().take(6).enumerate() {
                                            let sel = index == self.gallery_selected;
                                            let (r, resp) = ui.allocate_exact_size(Vec2::splat(40.0), egui::Sense::click());
                                            if let Some(tex) = &item.texture {
                                                theme::paint_rounded_image(
                                                    ui.painter(),
                                                    tex.id(),
                                                    r,
                                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                    8,
                                                    theme::GLASS_LO,
                                                );
                                            } else {
                                                ui.painter().rect_filled(r, egui::CornerRadius::same(8), theme::GLASS_LO);
                                            }
                                            ui.painter().rect_stroke(
                                                r,
                                                egui::CornerRadius::same(8),
                                                Stroke::new(if sel { 2.0_f32 } else { 1.0_f32 }, if sel { theme::ACCENT } else { theme::EDGE }),
                                                egui::StrokeKind::Inside,
                                            );
                                            if resp.clicked() { pick_recent = Some(index); }
                                        }
                                    });
                                } else {
                                    let gallery_failed = self.results.get("gallery_recent").is_some_and(|r| r.tone == ERR);
                                    let heading = if self.gallery_loading { "正在读取最近作品" } else if gallery_failed { "暂时无法读取最近作品" } else { "第一件作品还在梦境边缘" };
                                    ui.horizontal(|ui| {
                                        if let Some(em) = &self.moon_empty_tex {
                                            let (er, _) = ui.allocate_exact_size(Vec2::splat(88.0), egui::Sense::hover());
                                            ui.painter().image(em.id(), er, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                                            ui.add_space(8.0);
                                        }
                                        ui.vertical(|ui| {
                                            ui.label(RichText::new(heading).size(theme::text::BODY).strong().color(theme::INK));
                                            ui.add_space(4.0);
                                            ui.label(RichText::new("去云端生图试一张吧，成品会自动落在工作区与图库里。").size(theme::text::MICRO).color(theme::DIM));
                                            ui.add_space(10.0);
                                            if !self.gallery_loading && !gallery_failed {
                                                if theme::primary_button(ui, "去云端生图", true, Vec2::new(132.0, 34.0)).clicked() {
                                                    nav_target = Some(Section::CloudImage);
                                                }
                                            }
                                        });
                                    });
                                }
                            });
                    });

                    ui.add_space(half_gap);

                    // 右卡：创作通道与工作台脉搏
                    ui.allocate_ui_with_layout(Vec2::new(col_w, card_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        theme::glass_card()
                            .fill(Color32::from_rgba_unmultiplied(44, 42, 92, 134))
                            .show(ui, |ui| {
                                ui.set_min_height(card_h - 32.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("创作通道").size(theme::text::SUBTITLE).strong().color(theme::INK));
                                    let (sr, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                                    theme::sparkle(ui.painter(), sr.center(), 4.5, theme::ACCENT);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("配置渠道").clicked() {
                                            nav_target = Some(Section::Profiles);
                                        }
                                    });
                                });
                                ui.add_space(8.0);
                                if let Some(active) = self.profiles.iter().find(|p| p.id == self.selected_profile_id).or_else(|| self.profiles.first()) {
                                    ui.label(RichText::new(&active.label).size(theme::text::BODY).strong().color(theme::INK));
                                    let model_name = if self.image_model.is_empty() { active.model.as_str() } else { self.image_model.as_str() };
                                    ui.label(RichText::new(format!("{} · {model_name}", active.provider)).size(theme::text::MICRO).color(theme::DIM));
                                    ui.add_space(8.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                        let cred_ok = active.credential_configured == Some(true);
                                        let cred_label = if cred_ok { "密钥已就绪" } else { "缺密钥 · 去配置" };
                                        let cred_tone = if cred_ok { theme::OK } else { theme::WARN };
                                        let cred_resp = draw_home_status_badge(ui, cred_label, cred_tone, true)
                                            .on_hover_text("点击前往「渠道设置」管理凭据与模型能力");
                                        if cred_resp.clicked() {
                                            nav_target = Some(Section::Profiles);
                                        }
                                        let caps = active.models.get(model_name);
                                        if caps.is_some_and(|c| c.edit_support) {
                                            let _ = draw_home_status_badge(ui, "支持编辑", theme::ACCENT, false);
                                        }
                                        if caps.is_some_and(|c| c.gif_support) {
                                            let _ = draw_home_status_badge(ui, "支持 GIF", theme::LAVENDER, false);
                                        }
                                    });
                                } else {
                                    ui.label(RichText::new("还没有云端渠道").size(theme::text::BODY).color(theme::WARN));
                                    ui.label(RichText::new("前往「渠道设置」接入一个图像模型即可开画。").size(theme::text::MICRO).color(theme::FAINT));
                                }
                                ui.add_space(10.0);
                                ui.separator();
                                ui.add_space(6.0);
                                let active_jobs = self.jobs.values().filter(|j| !is_terminal_job_state(&j.state)).count();
                                let job_note = if active_jobs > 0 {
                                    format!("当前有 {active_jobs} 个生成任务正在推进")
                                } else {
                                    format!("历史记录 {} 个 · 提示词工坊已就绪", self.jobs.len())
                                };
                                ui.label(RichText::new(job_note).size(theme::text::MICRO).color(theme::DIM));
                                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                                    if theme::primary_button(ui, "立即开始创作", true, Vec2::new(ui.available_width(), 36.0)).clicked() {
                                        nav_target = Some(Section::CloudImage);
                                    }
                                });
                            });
                    });
                });
                ui.add_space(theme::space::M);

                // 4. 创作箴言条（对应 About Me，满宽对齐右区）
                theme::glass_card()
                    .fill(Color32::from_rgba_unmultiplied(44, 42, 92, 122))
                    .inner_margin(egui::Margin::symmetric(18, 12))
                    .show(ui, |ui| {
                        ui.set_min_width((right_w - 38.0).max(200.0));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("创作笔记").size(theme::text::CAPTION).strong().color(theme::INK));
                            let (sr, _) = ui.allocate_exact_size(Vec2::splat(13.0), egui::Sense::hover());
                            theme::sparkle(ui.painter(), sr.center(), 4.5, theme::LAVENDER);
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("多模型并列对比、参考图续画、3D 星环展厅与 Antigravity MCP 共绘已全部就位。")
                                    .size(theme::text::MICRO)
                                    .color(theme::DIM),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if theme::pill_button(ui, "进入 3D 星环", true, Vec2::new(108.0, 26.0)).clicked() {
                                    let now = ui.ctx().input(|i| i.time);
                                    self.gallery_3d = true;
                                    self.gallery_carousel.blur();
                                    self.gallery_carousel.trigger_enter();
                                    self.gallery_view_transition.trigger(true, now);
                                    nav_target = Some(Section::Gallery);
                                }
                            });
                        });
                    });
                ui.add_space(theme::space::M);

                // 5. 底部 Quick Links ✦ 网格（全铺一行，不留底部空洞）
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Quick Links").size(theme::text::SUBTITLE).color(theme::INK));
                    let (sr, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                    theme::sparkle(ui.painter(), sr.center(), 4.5, Color32::WHITE);
                });
                ui.add_space(theme::space::S);
                const ENTRIES: [(Section, &str, &str); 8] = [
                    (Section::CloudImage, "云端生图", "生图与对比"),
                    (Section::Gallery, "作品图库", "3D星环展厅"),
                    (Section::Canvas, "设计画板", "可画与分镜"),
                    (Section::Video, "视频工坊", "剪辑与动画"),
                    (Section::Midi, "编曲工坊", "钢琴卷帘合成"),
                    (Section::RigStudio, "灵动工坊", "Live2D与物理"),
                    (Section::PromptWorkbench, "提示词工坊", "灵感与编译"),
                    (Section::Profiles, "渠道设置", "渠道与凭据"),
                ];
                let gap = 8.0_f32;
                let cols: usize = if right_w >= 540.0 {
                    4
                } else {
                    2
                };
                let item_w = ((right_w - gap * (cols as f32 - 1.0)) / cols as f32)
                    .floor()
                    .max(96.0);
                let card_h = if cols == 4 { 74.0 } else { 82.0 };
                for (row_idx, row) in ENTRIES.chunks(cols).enumerate() {
                    if row_idx > 0 {
                        ui.add_space(gap);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (section, title, subtitle) in row {
                            if theme::entry_card_sized(
                                ui,
                                section.icon_index(),
                                Vec2::new(item_w, card_h),
                                title,
                                subtitle,
                            )
                            .clicked()
                            {
                                nav_target = Some(*section);
                            }
                        }
                    });
                }
                if !self.save_status.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new(&self.save_status).size(theme::text::MICRO).color(OK));
                }
            });
        });

        if let Some(target) = nav_target {
            self.go_to(target);
        }
        if let Some(index) = pick_recent {
            if index != self.gallery_selected {
                self.gallery_selected = index;
                self.queue_gallery_thumbnail(index);
            }
        }
        if retry_clicked {
            if let Some(key) = self.gallery_items.get(self.gallery_selected).map(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id)) {
                self.gallery_thumbnail_requested.remove(&key);
            }
            if let Some(entry) = self.gallery_items.get_mut(self.gallery_selected) { entry.thumbnail_loading = false; }
            self.queue_gallery_thumbnail(self.gallery_selected);
        }
        if open_clicked { self.request_gallery_asset(true, None); }
        if save_clicked {
            if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                let file_name = format!("{}.{}", entry.item.asset_id, media_extension(&entry.item.media_type));
                if let Some(destination) = rfd::FileDialog::new().set_file_name(file_name).save_file() {
                    self.request_gallery_asset(false, Some(destination));
                }
            }
        }
        if copy_prompt_clicked {
            if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                if let Some(prompt) = entry.item.prompt.as_ref().filter(|p| !p.trim().is_empty()) {
                    ui.ctx().copy_text(prompt.clone());
                }
            }
        }
        if regenerate_clicked {
            if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                if let Some(prompt) = entry.item.prompt.clone() {
                    self.image_prompt = prompt;
                    if let Some(model) = entry.item.model.clone() {
                        self.image_model = model;
                    }
                    self.selected = Section::CloudImage;
                }
            }
        }
        self.draw_result(ui, "gallery_recent");
        if let Some((label, _)) = self.results.iter().find(|(label, result)| label.starts_with("gallery_thumbnail:") && result.tone == ERR) {
            let label = label.clone();
            self.draw_result(ui, &label);
        }
    }

    /// 作品图库：搜索 / 类型筛选 / 只看收藏 / 缩略图网格 / 加载更多。
    ///
    /// 网格尺寸与左侧缩略栏同源（78px 起、gap 6、正方形），
    /// 因为它们是同一个信息（作品缩略图），跨页面换一套尺寸会显得不是一套东西。
    fn draw_gallery(&mut self, ui: &mut egui::Ui) {
        theme::glass_card().show(ui, |ui| {
            // 第一行：搜索框 + 只看收藏
            ui.horizontal(|ui| {
                ui.label(RichText::new("搜索").size(11.5).color(FAINT));
                // 先给复选框留出固定宽度，再让输入框吃掉剩下的 —— 否则复选框会被挤出边界
                let width = (ui.available_width() - 92.0).max(160.0);
                // ★ 只用 TextEdit::background_color 不够：它会被外层 Frame 的填充覆盖，
                // 结果仍是白底。这里用一层深色 Frame 兜住，输入框自身保持透明。
                let response = theme::glass_sunken()
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.add_sized(
                            Vec2::new(width - 18.0, 26.0),
                            egui::TextEdit::singleline(&mut self.gallery_query)
                                .hint_text("提示词或模型名")
                                .background_color(Color32::TRANSPARENT)
                                .text_color(TEXT)
                                .frame(false),
                        )
                    })
                    .inner;
                if response.changed() {
                    self.gallery_search_due = Some(Instant::now() + Duration::from_millis(220));
                } else if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.gallery_search_due = None;
                    self.gallery_page_cursor = None;
                    self.queue_gallery_page();
                }
                let mut favorite = self.gallery_favorite_only;
                if ui.checkbox(&mut favorite, "只看收藏").changed() {
                    self.gallery_search_due = None;
                    self.gallery_favorite_only = favorite;
                    self.gallery_page_cursor = None;
                    self.queue_gallery_page();
                }
            });
            ui.add_space(8.0);
            // 第二行：类型筛选（胶囊，等价于成熟工作台的 provider/ratio 筛选）
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (value, label) in [("", "全部"), ("image", "图片"), ("video", "视频"), ("image/gif", "GIF")] {
                    let active = self.gallery_media.as_str() == value;
                    if theme::pill_button(ui, label, active, Vec2::new(62.0, 28.0)).clicked() && !active {
                        self.gallery_search_due = None;
                        self.gallery_media = value.to_owned();
                        self.gallery_page_cursor = None;
                        self.queue_gallery_page();
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("刷新").clicked() {
                        self.gallery_page_cursor = None;
                        self.queue_gallery_page();
                    }
                    // 二维 / 三维 切换：带丝滑星雾转场与 3D 入场推镜，零硬切
                    let now = ui.ctx().input(|i| i.time);
                    if theme::pill_button(ui, "3D 星环", self.gallery_3d, Vec2::new(76.0, 26.0)).clicked()
                        && !self.gallery_3d
                    {
                        self.gallery_3d = true;
                        let count = self.gallery_items.len();
                        if count > 0 {
                            let idx = self.gallery_selected.min(count - 1);
                            self.gallery_carousel.scroll_target = idx as f32;
                            self.gallery_carousel.scroll = idx as f32;
                        }
                        self.gallery_carousel.blur();
                        self.gallery_carousel.trigger_enter();
                        self.gallery_view_transition.trigger(true, now);
                    }
                    if theme::pill_button(ui, "平面", !self.gallery_3d, Vec2::new(54.0, 26.0)).clicked()
                        && self.gallery_3d
                    {
                        if let Some(vf) = self.gallery_carousel.visual_focus() {
                            if vf < self.gallery_items.len() {
                                self.gallery_selected = vf;
                            }
                        } else if !self.gallery_items.is_empty() {
                            let idx = self
                                .gallery_carousel
                                .scroll_target
                                .round()
                                .clamp(0.0, (self.gallery_items.len() - 1) as f32)
                                as usize;
                            self.gallery_selected = idx;
                        }
                        self.gallery_carousel.blur();
                        self.gallery_3d = false;
                        self.gallery_view_transition.trigger(false, now);
                    }
                    let shown = self.gallery_total.max(self.gallery_items.len());
                    ui.label(RichText::new(format!("共 {shown} 件")).size(11.0).color(FAINT));
                    // 批量工具：只在真有勾选时出现，平时不占地方。
                    if !self.gallery_checked.is_empty() {
                        let n = self.gallery_checked.len();
                        if ui.button(format!("打包下载 {n}")).clicked() {
                            if let Some(dest) = rfd::FileDialog::new()
                                .set_file_name("studio-bundle.zip")
                                .save_file()
                            {
                                let ids: Vec<String> = self.gallery_checked.iter().cloned().collect();
                                self.queue(Section::Gallery, "gallery_zip", ApiCall::GalleryZip { asset_ids: ids, destination: dest });
                            }
                        }
                        if ui.button("清空选择").clicked() {
                            self.gallery_checked.clear();
                        }
                    } else if !self.gallery_items.is_empty() {
                        if ui.button("全选").clicked() {
                            self.gallery_checked = self.gallery_items.iter().map(|entry| entry.item.asset_id.clone()).collect();
                        }
                    }
                });
            });
            // 第三行：按模型/工作流分类 —— 「继承丹房分类」就长在这里。
            //
            // 分类是从**当前已加载的这页数据**里归纳的，不是全库统计。
            // 理由：全库统计要再跑一次聚合查询，而用户看到的分类应该和眼前这批图对得上；
            // 翻页后分类跟着变，反而更接近「这批图有哪些来源」。
            if !self.gallery_model_facets.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new("来源").size(10.5).color(FAINT));
                    let mut pick: Option<Option<String>> = None;
                    let all_active = self.gallery_model_filter.is_none();
                    if ui.selectable_label(all_active, RichText::new("全部").size(11.0)).clicked() && !all_active {
                        pick = Some(None);
                    }
                    for (model, count) in self.gallery_model_facets.clone() {
                        let active = self.gallery_model_filter.as_deref() == Some(model.as_str());
                        let short = if model.chars().count() > 22 {
                            format!("{}…", model.chars().take(21).collect::<String>())
                        } else {
                            model.clone()
                        };
                        if ui
                            .selectable_label(active, RichText::new(format!("{short} · {count}")).size(11.0))
                            .clicked()
                            && !active
                        {
                            pick = Some(Some(model));
                        }
                    }
                    if let Some(next) = pick {
                        self.gallery_model_filter = next;
                        self.gallery_page_cursor = None;
                        self.queue_gallery_page();
                    }
                });
            }
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);
            if self.gallery_items.is_empty() {
                ui.add_space(48.0);
                ui.vertical_centered(|ui| {
                    if let Some(empty_tex) = &self.moon_empty_tex {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(136.0), egui::Sense::hover());
                        ui.painter().image(empty_tex.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                        ui.add_space(10.0);
                    }
                    let label = if self.gallery_loading { "正在读取作品…" } else { "还没有作品。生成一张，它就会出现在这里。" };
                    ui.label(RichText::new(label).size(13.0).color(FAINT));
                    if !self.gallery_loading {
                        ui.add_space(12.0);
                        if theme::primary_button(ui, "去云端生图", true, Vec2::new(136.0, 36.0)).clicked() {
                            self.go_to(Section::CloudImage);
                        }
                    }
                });
                ui.add_space(48.0);
                return;
            }
            // 三维视图走另一条路：它不需要分页网格，也不需要右侧详情栏。
            let gallery_content_rect = ui.available_rect_before_wrap();
            let view_now = ui.ctx().input(|i| i.time);
            if self.gallery_3d {
                self.draw_gallery_3d(ui);
                if self
                    .gallery_view_transition
                    .paint_curtain(ui.painter(), gallery_content_rect, view_now)
                {
                    ui.ctx().request_repaint();
                }
                self.draw_gallery_fullscreen(ui.ctx());
                return;
            }
            // 平面总览键盘 ←/→ 丝滑切换当前作品
            if !self.gallery_fullscreen && !ui.ctx().wants_keyboard_input() && self.gallery_items.len() > 1 {
                let mut key_step: isize = 0;
                if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                    key_step = -1;
                } else if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                    key_step = 1;
                }
                if key_step != 0 {
                    let total = self.gallery_items.len();
                    let next = ((self.gallery_selected as isize + key_step).rem_euclid(total as isize)) as usize;
                    let next_key = self.gallery_items[next].item.asset_id.clone();
                    let next_tex = self.gallery_items[next]
                        .preview
                        .clone()
                        .or_else(|| self.gallery_items[next].texture.clone());
                    self.gallery_detail_crossfade.sync_or_trigger(
                        &next_key,
                        next_tex.as_ref(),
                        key_step as f32,
                        view_now,
                    );
                    self.gallery_selected = next;
                    self.queue_gallery_thumbnail(next);
                    self.queue_gallery_preview(next);
                }
            }
            // 作品卡片网格：图 + 模型名 + 提示词摘要 + 尺寸·时间 + 收藏。
            // 尺寸取自 dsh-image-gen 图库：卡片约 260 宽、行列 gap 14，能在 1400 宽下排 4–5 列。
            let card_w = 246.0f32;
            let gap = 14.0f32;
            let text_h = 64.0f32;
            let mut chosen = None;
            let mut favorite_target = None;
            let mut checked_toggle: Option<String> = None;
            // ★ 三栏：左网格 / 右详情。参考实现就是这个结构（历史 | 画布 | 参数），
            //   我们原来只有网格，「点开一张图」之后没有任何地方能看它。
            let detail_w = if ui.available_width() > 1100.0 { 372.0 } else { 0.0 };
            let grid_w = (ui.available_width() - detail_w - if detail_w > 0.0 { 12.0 } else { 0.0 }).max(240.0);
            let mut open_fullscreen = false;
            ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(grid_w, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // ★ 宽度必须在 ScrollArea 内部取：外面取到的是滚动条之前的宽度，
                // 按那个算列数会多排一列，最后一张被挤出右边界。
                // 留出滚动条与描边的余量：按满宽算会让最后一列被右边界切掉。
                let available = (ui.available_width() - 16.0).max(200.0);
                let mut columns = (((available + gap) / (card_w + gap)).floor() as usize).max(1);
                // 兜底：万一算出来仍然越界，就减一列，绝不让行宽超过 available。
                while columns > 1 && columns as f32 * card_w + (columns as f32 - 1.0) * gap > available {
                    columns -= 1;
                }
                let side = ((available - gap * (columns as f32 - 1.0)) / columns as f32).max(120.0);
                // 生成图多为 1:1 或 3:2；图区用接近方形（0.88）能让 1:1 的图少裁一点，
                // 之前 0.72 会把方图上下切掉近三成，看着像"只显示了局部"。
                let image_h = (side * 0.88).round();
                let card_h = image_h + text_h;
                let mut index = 0usize;
                while index < self.gallery_items.len() {
                    // 每一行先向布局申请一条完整的横向带，再在这条带里按像素摆卡片。
                    // 最稳：行宽就是 available，卡片坐标自己算，不依赖 horizontal 的
                    // item_spacing 累积 —— 那样最后一行不足列数时会整体左移叠在一起。
                    let row_count = (self.gallery_items.len() - index).min(columns);
                    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(available, card_h), egui::Sense::hover());
                    {
                        for offset in 0..row_count {
                            let i = index + offset;
                            let selected = self.gallery_selected == i;
                            let card_left = row_rect.left() + offset as f32 * (side + gap);
                            let card_rect = egui::Rect::from_min_size(egui::pos2(card_left, row_rect.top()), Vec2::new(side, card_h));
                            let response = ui.interact(card_rect, ui.id().with(("gal_card", i)), egui::Sense::click());
                            let (rect, response) = (card_rect, response);
                            let hover = theme::hover_progress(ui.ctx(), ("gal_hover", i), response.hovered());
                            let sel = theme::hover_progress(ui.ctx(), ("gal_sel", i), selected);
                            // 抬起：整张卡上浮 2px，阴影跟着加深
                            let rect = rect.translate(egui::vec2(0.0, -2.0 * hover));
                            let radius = egui::CornerRadius::same(12);
                            let painter = ui.painter();
                            for (spread, base) in [(6.0f32, 24u8), (3.0, 30), (1.0, 36)] {
                                let alpha = (base as f32 * (0.6 + 0.4 * hover)) as u8;
                                painter.rect_filled(rect.expand(spread), egui::CornerRadius::same((12.0 + spread) as u8), Color32::from_rgba_unmultiplied(4, 8, 20, alpha));
                            }
                            // 卡片底：比面板再深一档并更实，否则在这块深色背景上
                            // 边框整片看不见，卡片像浮在空里（截图里就是这样）。
                            let base_alpha = (196.0 + 28.0 * hover) as u8;
                            painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(32, 30, 74, base_alpha));
                            painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(236, 232, 255, 28 + (38.0 * hover) as u8)), egui::StrokeKind::Inside);
                            // 图片区：上半部分，圆角只在上两角
                            let image_rect = egui::Rect::from_min_size(rect.min, Vec2::new(rect.width(), image_h));
                            let image_radius = egui::CornerRadius { nw: 12, ne: 12, sw: 0, se: 0 };
                            let _ = image_radius;
                            if let Some(texture) = self.gallery_items[i].texture.clone() {
                                let size = texture.size_vec2();
                                let target = image_rect.width() / image_rect.height().max(1.0);
                                let actual = size.x / size.y.max(1.0);
                                // 铺满 + 居中裁切（等价 object-fit: cover）
                                let uv = if actual > target {
                                    let crop = target / actual;
                                    egui::Rect::from_min_max(egui::pos2((1.0 - crop) * 0.5, 0.0), egui::pos2((1.0 + crop) * 0.5, 1.0))
                                } else {
                                    let crop = actual / target;
                                    egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - crop) * 0.5), egui::pos2(1.0, (1.0 + crop) * 0.5))
                                };
                                // ★ 3D 倾斜：指针在卡片里的位置决定它朝哪边转。
                                //
                                //   用四角变形而不是真 3D 矩阵 —— 卡片是平面，
                                //   只要让**近侧边变长、远侧边变短**，人眼就读出「它转向我了」。
                                //   hover=0 时 tilt 也是 0，所以静止状态下完全不歪。
                                let (tilt_x, tilt_y) = if hover > 0.01 {
                                    match ui.ctx().pointer_hover_pos() {
                                        Some(pointer) => {
                                            let nx = ((pointer.x - image_rect.center().x) / (image_rect.width() * 0.5)).clamp(-1.0, 1.0);
                                            let ny = ((pointer.y - image_rect.center().y) / (image_rect.height() * 0.5)).clamp(-1.0, 1.0);
                                            (nx * hover, ny * hover)
                                        }
                                        None => (0.0, 0.0),
                                    }
                                } else {
                                    (0.0, 0.0)
                                };
                                if tilt_x.abs() > 0.01 || tilt_y.abs() > 0.01 {
                                    // depth 给 0.10：再大就成「纸片翻折」，不是卡片了。
                                    let corners = theme::card_corners(image_rect, tilt_x, tilt_y, 0.10);
                                    theme::paint_quad_textured(painter, texture.id(), corners, uv, Color32::WHITE);
                                } else {
                                    painter.image(texture.id(), image_rect, uv, Color32::WHITE);
                                }
                            } else {
                                painter.rect_filled(image_rect, egui::CornerRadius { nw: 12, ne: 12, sw: 0, se: 0 }, theme::GLASS_LO);
                                painter.text(image_rect.center(), egui::Align2::CENTER_CENTER, "载入中", egui::FontId::proportional(12.0), FAINT);
                            }
                            // 文字区：模型名 / 提示词一行 / 尺寸·时间
                            let item = &self.gallery_items[i].item;
                            let text_left = rect.left() + 12.0;
                            let mut ty = image_rect.bottom() + 9.0;
                            let model = item.model.clone().unwrap_or_else(|| media_type_label(&item.media_type).to_owned());
                            painter.text(egui::pos2(text_left, ty), egui::Align2::LEFT_TOP, &model, egui::FontId::proportional(11.5), Color32::from_rgb(150, 200, 255));
                            ty += 17.0;
                            let prompt = item.prompt.clone().unwrap_or_else(|| "（没有记录提示词）".to_owned());
                            painter.text(egui::pos2(text_left, ty), egui::Align2::LEFT_TOP, truncate_middle(&prompt, 26), egui::FontId::proportional(12.0), TEXT);
                            ty += 18.0;
                            let size_label = match (item.width, item.height) {
                                (Some(w), Some(h)) => format!("{w}×{h} · {}", gallery_created_at(&item.created_at)),
                                _ => gallery_created_at(&item.created_at),
                            };
                            painter.text(egui::pos2(text_left, ty), egui::Align2::LEFT_TOP, size_label, egui::FontId::proportional(10.5), FAINT);
                            // 多选框：左上角。收藏在右上，勾选在左上 —— 两个角互不打架，
                            // 也让「看这张」和「对这张动手」在位置上区分开。
                            let asset_id = self.gallery_items[i].item.asset_id.to_string();
                            let checked = self.gallery_checked.contains(&asset_id);
                            if checked || hover > 0.05 {
                                let box_center = egui::pos2(rect.left() + 15.0, rect.top() + 15.0);
                                let box_rect = egui::Rect::from_center_size(box_center, Vec2::splat(16.0));
                                painter.rect_filled(box_rect, egui::CornerRadius::same(4), if checked { ACCENT } else { Color32::from_rgba_unmultiplied(12, 16, 26, (200.0 * hover) as u8) });
                                painter.rect_stroke(box_rect, egui::CornerRadius::same(4), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, (140.0 * if checked { 1.0 } else { hover }) as u8)), egui::StrokeKind::Inside);
                                if checked {
                                    // 一个简单的对勾，两点折线。
                                    let c = box_center;
                                    painter.line_segment([egui::pos2(c.x - 4.0, c.y), egui::pos2(c.x - 1.0, c.y + 3.0)], Stroke::new(1.8_f32, Color32::WHITE));
                                    painter.line_segment([egui::pos2(c.x - 1.0, c.y + 3.0), egui::pos2(c.x + 4.0, c.y - 3.0)], Stroke::new(1.8_f32, Color32::WHITE));
                                }
                                let hit = egui::Rect::from_center_size(box_center, Vec2::splat(24.0));
                                if hover > 0.2 && ui.ctx().pointer_hover_pos().is_some_and(|p| hit.contains(p)) && ui.input(|i| i.pointer.primary_clicked()) {
                                    checked_toggle = Some(asset_id.clone());
                                }
                            }
                            // 收藏角标：右上角一颗星，悬停才浮出未收藏的那颗
                            let favorite = self.gallery_items[i].item.favorite;
                            if favorite || hover > 0.05 {
                                let center = egui::pos2(rect.right() - 13.0, rect.top() + 13.0);
                                painter.circle_filled(center, 9.0, Color32::from_rgba_unmultiplied(12, 16, 26, (200.0 * if favorite { 1.0 } else { hover }) as u8));
                                theme::star(painter, center, 6.0, if favorite { Color32::from_rgb(255, 206, 92) } else { Color32::from_rgba_unmultiplied(255, 255, 255, (200.0 * hover) as u8) });
                                let star_rect = egui::Rect::from_center_size(center, Vec2::splat(22.0));
                                if hover > 0.2 && ui.ctx().pointer_hover_pos().is_some_and(|p| star_rect.contains(p)) && ui.input(|i| i.pointer.primary_clicked()) {
                                    favorite_target = Some(self.gallery_items[i].item.asset_id.to_string());
                                }
                            }
                            if sel > 0.01 {
                                painter.rect_stroke(rect, radius, Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(theme::ACCENT.r(), theme::ACCENT.g(), theme::ACCENT.b(), (255.0 * sel) as u8)), egui::StrokeKind::Inside);
                            } else if hover > 0.01 {
                                painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(theme::LAVENDER.r(), theme::LAVENDER.g(), theme::LAVENDER.b(), (165.0 * hover) as u8)), egui::StrokeKind::Inside);
                            }
                            if response.clicked() {
                                chosen = Some(i);
                            }
                            let item = &self.gallery_items[i].item;
                            let size = match (item.width, item.height) {
                                (Some(w), Some(h)) => format!("{w}×{h}"),
                                _ => "尺寸未知".to_owned(),
                            };
                            response.on_hover_text(format!("{} · {} · {}", media_type_label(&item.media_type), size, gallery_created_at(&item.created_at)));
                        }
                    }
                    ui.add_space(gap);
                    index += columns;
                }
                // 加载更多：还有下一页时给一个明确的入口，不做无限滚动（滚到底再加载容易误判"没反应"）
                if self.gallery_next_cursor.is_some() {
                    ui.add_space(6.0);
                    if ui.add_sized(Vec2::new(ui.available_width(), 32.0), egui::Button::new("加载更多")).clicked() {
                        self.queue_gallery_more();
                    }
                }
            });
            });
            if detail_w > 0.0 {
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(Vec2::new(detail_w, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                    self.draw_gallery_detail(ui, &mut open_fullscreen);
                });
            }
            });
            if let Some(target) = favorite_target {
                self.queue(Section::Gallery, "gallery_favorite", ApiCall::GalleryFavorite { asset_id: target });
            }
            if let Some(asset_id) = checked_toggle {
                if !self.gallery_checked.remove(&asset_id) {
                    self.gallery_checked.insert(asset_id);
                }
            }
            if let Some(index) = chosen {
                if index != self.gallery_selected {
                    let dir = if index > self.gallery_selected { 1.0_f32 } else { -1.0_f32 };
                    if let Some(next_entry) = self.gallery_items.get(index) {
                        let next_key = next_entry.item.asset_id.clone();
                        let next_tex = next_entry
                            .preview
                            .clone()
                            .or_else(|| next_entry.texture.clone());
                        self.gallery_detail_crossfade.sync_or_trigger(
                            &next_key,
                            next_tex.as_ref(),
                            dir,
                            view_now,
                        );
                    }
                    self.gallery_selected = index;
                    self.queue_gallery_thumbnail(index);
                    self.queue_gallery_preview(index);
                }
            }
            if self
                .gallery_view_transition
                .paint_curtain(ui.painter(), gallery_content_rect, view_now)
            {
                ui.ctx().request_repaint();
            }
            if open_fullscreen {
                self.gallery_lightbox_crossfade.reset();
                self.gallery_fullscreen = true;
            }
        });
        self.draw_gallery_fullscreen(ui.ctx());
    }

    /// 大图全屏：覆盖整窗的预览，滚轮缩放 + 拖拽平移 + Esc/点击背景关闭。
    ///
    /// 单独一个浮层而不是「把详情面板放大」：全屏时要的是**没有别的东西干扰**，
    /// 而详情面板旁边永远有网格和工具栏。
    fn draw_gallery_fullscreen(&mut self, ctx: &egui::Context) {
        if !self.gallery_fullscreen {
            return;
        }
        let Some(entry) = self.gallery_items.get(self.gallery_selected) else {
            self.gallery_fullscreen = false;
            self.gallery_lightbox_crossfade.reset();
            return;
        };
        let current_key = entry.item.asset_id.clone();
        let texture = entry.preview.clone().or_else(|| entry.texture.clone());
        let screen = ctx.screen_rect();
        let now = ctx.input(|i| i.time);
        let mut close = false;
        egui::Area::new(egui::Id::new("gallery_fullscreen"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, Color32::from_rgba_unmultiplied(6, 8, 12, 246));
                if let Some(texture) = texture.as_ref() {
                    let size = texture.size_vec2();
                    let fit = ((rect.width() - 80.0) / size.x).min((rect.height() - 80.0) / size.y).max(0.01);
                    if resp.hovered() {
                        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                        if scroll.abs() > 0.01 {
                            let old = self.preview_zoom;
                            let factor = (1.0 + scroll * 0.0018).clamp(0.9, 1.1);
                            let new = (old * factor).clamp(0.25, 8.0);
                            if (new - old).abs() > f32::EPSILON {
                                let center = rect.center() + self.preview_pan;
                                if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                                    let ratio = 1.0 - new / old;
                                    self.preview_pan += (pointer - center) * ratio;
                                }
                                self.preview_zoom = new;
                            }
                        }
                    }
                    if resp.dragged() && self.preview_zoom > 1.0 {
                        self.preview_pan += resp.drag_delta();
                    }
                    let clipped = ui.painter().with_clip_rect(rect);
                    let unzoomed = (self.preview_zoom - 1.0).abs() <= 0.005
                        && self.preview_pan.length_sq() < 1.0;
                    if unzoomed {
                        let fit_bounds = rect.shrink2(Vec2::new(40.0, 40.0));
                        if self.gallery_lightbox_crossfade.paint_image(
                            &clipped,
                            fit_bounds,
                            &current_key,
                            texture,
                            now,
                            8,
                        ) {
                            ctx.request_repaint();
                        }
                    } else {
                        let image_rect = egui::Rect::from_center_size(
                            rect.center() + self.preview_pan,
                            size * fit * self.preview_zoom,
                        );
                        clipped.image(
                            texture.id(),
                            image_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                }
                let total = self.gallery_items.len();
                let current_num = self.gallery_selected + 1;
                ui.painter().text(
                    egui::pos2(rect.center().x, rect.top() + 26.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{current_num} / {total} · 滚轮缩放 · 拖拽平移 · ←/→ 翻页 · Esc 关闭 · {}%", (self.preview_zoom * 100.0).round() as i32),
                    egui::FontId::proportional(12.0),
                    Color32::from_rgba_unmultiplied(228, 224, 248, 220),
                );
                let mut step_delta: isize = 0;
                if total > 1 {
                    if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                        step_delta = -1;
                    } else if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                        step_delta = 1;
                    }
                    let btn_y = rect.center().y;
                    let left_btn = egui::Rect::from_center_size(egui::pos2(rect.left() + 42.0, btn_y), Vec2::splat(44.0));
                    let right_btn = egui::Rect::from_center_size(egui::pos2(rect.right() - 42.0, btn_y), Vec2::splat(44.0));
                    let left_resp = ui.interact(left_btn, ui.id().with("fs_prev"), egui::Sense::click());
                    let right_resp = ui.interact(right_btn, ui.id().with("fs_next"), egui::Sense::click());
                    for (btn_rect, resp, glyph) in [(left_btn, &left_resp, "‹"), (right_btn, &right_resp, "›")] {
                        let hov = resp.hovered();
                        ui.painter().circle_filled(btn_rect.center(), 20.0, Color32::from_rgba_unmultiplied(40, 38, 86, if hov { 225 } else { 170 }));
                        ui.painter().circle_stroke(btn_rect.center(), 20.0, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(238, 234, 255, if hov { 180 } else { 90 })));
                        ui.painter().text(btn_rect.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::proportional(24.0), theme::INK);
                        if hov { ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand); }
                    }
                    if left_resp.clicked() { step_delta = -1; }
                    if right_resp.clicked() { step_delta = 1; }
                }
                if step_delta != 0 && total > 1 {
                    let next = ((self.gallery_selected as isize + step_delta).rem_euclid(total as isize)) as usize;
                    let next_key = self.gallery_items[next].item.asset_id.clone();
                    let next_tex = self.gallery_items[next]
                        .preview
                        .clone()
                        .or_else(|| self.gallery_items[next].texture.clone());
                    self.gallery_lightbox_crossfade.sync_or_trigger(
                        &next_key,
                        next_tex.as_ref(),
                        step_delta as f32,
                        now,
                    );
                    self.gallery_selected = next;
                    if self.gallery_3d && self.gallery_carousel.focus.is_some() {
                        self.gallery_carousel.focus_on(next);
                    }
                    self.preview_zoom = 1.0;
                    self.preview_pan = egui::Vec2::ZERO;
                    self.queue_gallery_thumbnail(next);
                    self.queue_gallery_preview(next);
                }
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                // 只有点背景（且没点切图按钮）才关，避免误触
                if resp.clicked() && step_delta == 0 {
                    close = true;
                }
            });
        if close {
            self.gallery_fullscreen = false;
            self.gallery_lightbox_crossfade.reset();
            self.preview_zoom = 1.0;
            self.preview_pan = egui::Vec2::ZERO;
        }
    }

    /// 三维图库：作品排成一面微弧的墙，可以绕行、推拉。
    ///
    /// 这是「同一批数据、另一种看法」——不是替换二维网格，是给它一个兄弟。
    /// 二维适合「找某一张」，三维适合「感受这一批」。
    /// 三维图库：环形轮播，点一张推近。
    ///
    /// 3D 月下星环展厅：
    /// - 3 种空间阵型（星环 / 螺旋星梯 / 弧面巨幕）一镜到底实时形变；
    /// - 真实 3D 透视地面星轨格网 + 每张画的渐隐镜面倒影；
    /// - 原生画幅自适应、失重漂浮、悬停法线前跃、物理惯性飞轮、键盘翻页与琉璃详情浮卡。
    fn draw_gallery_3d(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(available.x, available.y.max(420.0)),
            egui::Sense::click_and_drag(),
        );
        let count = self.gallery_items.len();
        let time = ui.ctx().input(|i| i.time);
        let painter = ui.painter().with_clip_rect(rect);

        // ---- 1. 深邃月夜展厅苍穹 + 镜面地面渐变 ----
        let horizon_y = rect.top() + rect.height() * 0.64;
        let sky_top = Color32::from_rgb(10, 11, 26);
        let sky_mid = Color32::from_rgb(20, 20, 50);
        let floor_hi = Color32::from_rgb(15, 16, 38);
        let floor_lo = Color32::from_rgb(7, 8, 18);
        let mut bg = egui::Mesh::default();
        bg.colored_vertex(rect.left_top(), sky_top);
        bg.colored_vertex(rect.right_top(), sky_top);
        bg.colored_vertex(egui::pos2(rect.left(), horizon_y), sky_mid);
        bg.colored_vertex(egui::pos2(rect.right(), horizon_y), sky_mid);
        bg.colored_vertex(egui::pos2(rect.left(), horizon_y + 2.0), floor_hi);
        bg.colored_vertex(egui::pos2(rect.right(), horizon_y + 2.0), floor_hi);
        bg.colored_vertex(rect.left_bottom(), floor_lo);
        bg.colored_vertex(rect.right_bottom(), floor_lo);
        bg.add_triangle(0, 1, 2);
        bg.add_triangle(1, 3, 2);
        bg.add_triangle(4, 5, 6);
        bg.add_triangle(5, 7, 6);
        painter.add(egui::Shape::mesh(bg));
        // 地平线微晕 + 丝滑连续渐变中心月晕（三角扇 GPU 插值，无硬边色带）
        painter.line_segment(
            [egui::pos2(rect.left() + 24.0, horizon_y), egui::pos2(rect.right() - 24.0, horizon_y)],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(156, 168, 255, 36)),
        );
        theme::paint_glow(
            &painter,
            rect,
            0.5,
            0.56,
            0.52,
            Color32::from_rgba_unmultiplied(136, 150, 255, 58),
        );
        theme::paint_glow(
            &painter,
            rect,
            0.5,
            0.84,
            0.44,
            Color32::from_rgba_unmultiplied(178, 146, 248, 36),
        );
        // 展厅内部叠加稀疏 3D 微星
        theme::paint_starfield_3d(&painter, rect, time, self.parallax, 0.35, 0.2);

        // 描边外框
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(14),
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(212, 206, 255, 58)),
            egui::StrokeKind::Inside,
        );

        if count == 0 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "星环展厅虚位以待 —— 先去「云端生图」创作一幅作品吧",
                egui::FontId::proportional(13.5),
                theme::DIM,
            );
            return;
        }

        // 每张作品的原生画幅比（优先取已加载纹理尺寸，其次用元数据宽高）
        let aspects: Vec<f32> = self
            .gallery_items
            .iter()
            .map(|e| {
                if let Some(tex) = &e.texture {
                    let s = tex.size_vec2();
                    s.x / s.y.max(1.0)
                } else if let (Some(w), Some(h)) = (e.item.width, e.item.height) {
                    w as f32 / (h.max(1) as f32)
                } else {
                    1.25
                }
            })
            .collect();

        // ---- 2. 3D 交互（悬停微视差 + 惯性拖动 + 滚轮 + 键盘 ←/→/Esc）----
        if response.hovered() {
            if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                let nx = ((pointer.x - rect.center().x) / (rect.width() * 0.5)).clamp(-1.0, 1.0);
                let ny = ((pointer.y - rect.center().y) / (rect.height() * 0.5)).clamp(-1.0, 1.0);
                self.gallery_carousel.set_look(nx, ny);
            }
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.01 {
                self.gallery_carousel.wheel(scroll, count);
            }
        } else {
            self.gallery_carousel.set_look(0.0, 0.0);
        }

        let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.08);
        if response.dragged() {
            self.gallery_carousel.drag_with_dt(response.drag_delta(), count, dt);
        } else {
            self.gallery_carousel.settle_dt(dt);
        }

        if !self.gallery_fullscreen && !ui.ctx().wants_keyboard_input() {
            if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                self.gallery_carousel.step(1, count);
                let next_idx = self
                    .gallery_carousel
                    .visual_focus()
                    .unwrap_or_else(|| self.gallery_carousel.scroll_target.round().clamp(0.0, (count.saturating_sub(1)) as f32) as usize);
                self.gallery_selected = next_idx;
                if self.gallery_carousel.focus.is_some() {
                    self.queue_gallery_thumbnail(next_idx);
                    self.queue_gallery_preview(next_idx);
                }
            }
            if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                self.gallery_carousel.step(-1, count);
                let next_idx = self
                    .gallery_carousel
                    .visual_focus()
                    .unwrap_or_else(|| self.gallery_carousel.scroll_target.round().clamp(0.0, (count.saturating_sub(1)) as f32) as usize);
                self.gallery_selected = next_idx;
                if self.gallery_carousel.focus.is_some() {
                    self.queue_gallery_thumbnail(next_idx);
                    self.queue_gallery_preview(next_idx);
                }
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) && self.gallery_carousel.focus.is_some() {
                self.gallery_carousel.blur();
            }
        }

        // 先按当前相机算悬停命中的 3D 卡片，再喂给帧率无关弹簧推进 hover_weights
        let base_cam = self.gallery_carousel.camera_styled(rect, count, &aspects, time, None);
        let base_tiles = self.gallery_carousel.layout_styled(count, &aspects, time, None);
        let mut front_to_back: Vec<usize> = (0..base_tiles.len()).collect();
        front_to_back.sort_by(|&a, &b| {
            base_tiles[a]
                .view_depth(&base_cam)
                .partial_cmp(&base_tiles[b].view_depth(&base_cam))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let hovered_tile = if response.hovered() && !response.dragged() {
            ui.ctx().pointer_hover_pos().and_then(|pointer| {
                front_to_back.iter().copied().find(|&index| {
                    base_tiles[index]
                        .screen_quad(&base_cam, rect)
                        .is_some_and(|q| crate::gallery3d::point_in_quad(pointer, q))
                })
            })
        } else {
            None
        };
        self.gallery_3d_hover = hovered_tile;
        if self.gallery_carousel.advance_interactive_with_hover(
            dt,
            count,
            response.dragged(),
            hovered_tile,
        ) {
            ui.ctx().request_repaint();
        }
        if hovered_tile.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let panel_alpha = self.gallery_carousel.focus_panel_alpha();
        let panel_w = (rect.width() * 0.26).clamp(256.0, 340.0);
        let focus_nav_left = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 34.0, rect.center().y),
            Vec2::splat(44.0),
        );
        let focus_nav_right = egui::Rect::from_center_size(
            egui::pos2(rect.right() - panel_w - 46.0, rect.center().y),
            Vec2::splat(44.0),
        );
        if response.clicked() {
            // 避免点到顶部阵型浮条、聚焦左右切图按钮或右侧详情浮卡时误触发退回
            let pointer = ui.ctx().pointer_hover_pos();
            let in_top_hud = pointer.is_some_and(|p| p.y < rect.top() + 52.0);
            let in_detail_panel = self.gallery_carousel.focus.is_some()
                && panel_alpha > 0.15
                && pointer.is_some_and(|p| p.x > rect.right() - panel_w - 28.0);
            let in_focus_nav = self.gallery_carousel.focus.is_some()
                && panel_alpha > 0.15
                && count > 1
                && pointer.is_some_and(|p| {
                    focus_nav_left.expand(8.0).contains(p) || focus_nav_right.expand(8.0).contains(p)
                });
            if !in_top_hud && !in_detail_panel && !in_focus_nav {
                match hovered_tile {
                    Some(index) => {
                        self.gallery_selected = index;
                        self.gallery_carousel.focus_on(index);
                        self.queue_gallery_preview(index);
                    }
                    None => self.gallery_carousel.blur(),
                }
            }
        }

        // ---- 3. 最终 3D 渲染（含悬停跃起、透视地面星轨、镜面倒影与远景景深）----
        let camera = self.gallery_carousel.camera_styled(rect, count, &aspects, time, hovered_tile);
        let tiles = self.gallery_carousel.layout_styled(count, &aspects, time, hovered_tile);
        let floor_y = crate::gallery3d::FLOOR_Y;

        // 3a. 三维透视地面发光星轨圆环 + 径向星脉
        let ring_center_z = -crate::gallery3d::RING_RADIUS;
        for (ring_i, radius) in [560.0_f32, 1120.0, crate::gallery3d::RING_RADIUS, 2180.0].iter().enumerate() {
            const SEGS: usize = 64;
            let alpha = match ring_i {
                2 => 64u8,
                1 => 40,
                _ => 24,
            };
            let stroke = Stroke::new(
                if ring_i == 2 { 1.3_f32 } else { 0.9_f32 },
                Color32::from_rgba_unmultiplied(158, 174, 255, alpha),
            );
            let mut prev: Option<egui::Pos2> = None;
            for step in 0..=SEGS {
                let a = std::f32::consts::TAU * (step as f32 / SEGS as f32) + (time * 0.04) as f32;
                let wx = a.sin() * *radius;
                let wz = ring_center_z + a.cos() * *radius;
                let pt = camera.project_floor(wx, wz, floor_y, rect);
                if let (Some(p0), Some(p1)) = (prev, pt) {
                    if rect.expand(240.0).contains(p0) || rect.expand(240.0).contains(p1) {
                        painter.line_segment([p0, p1], stroke);
                    }
                }
                prev = pt;
            }
        }
        // 12 道径向星线
        for spoke in 0..12 {
            let a = std::f32::consts::TAU * (spoke as f32 / 12.0) + (time * 0.025) as f32;
            let inner = camera.project_floor(a.sin() * 480.0, ring_center_z + a.cos() * 480.0, floor_y, rect);
            let outer = camera.project_floor(a.sin() * 2200.0, ring_center_z + a.cos() * 2200.0, floor_y, rect);
            if let (Some(p0), Some(p1)) = (inner, outer) {
                painter.line_segment(
                    [p0, p1],
                    Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(150, 162, 245, 22)),
                );
            }
        }

        // 画家算法：由远及近绘制每张作品的倒影与本体
        let mut back_to_front: Vec<usize> = (0..tiles.len()).collect();
        back_to_front.sort_by(|&a, &b| {
            tiles[b]
                .view_depth(&camera)
                .partial_cmp(&tiles[a].view_depth(&camera))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let min_depth = back_to_front
            .last()
            .map(|&i| tiles[i].view_depth(&camera))
            .unwrap_or(800.0);

        let visual_focus = self.gallery_carousel.visual_focus();
        let focus_prev = self.gallery_carousel.focus_prev();
        let focus_sw = self.gallery_carousel.focus_switch_progress();

        // 先绘所有作品的镜面地面倒影（仅在非巨幕排布时地面反射最真实）
        if self.gallery_carousel.formation != crate::gallery3d::Formation::Wall {
            for &index in &back_to_front {
                let Some(refl) = tiles[index].reflection_quad(&camera, rect, floor_y) else { continue; };
                let focused = visual_focus == Some(index) && self.gallery_carousel.zoom > 0.25;
                let hover_w = self.gallery_carousel.hover_weight(index).clamp(0.0, 1.0);
                let top_alpha = if focused {
                    (52.0 + 32.0 * self.gallery_carousel.zoom).round().clamp(52.0, 86.0) as u8
                } else {
                    (52.0 + 24.0 * hover_w).round().clamp(52.0, 80.0) as u8
                };
                if let Some(tex) = self
                    .gallery_items
                    .get(index)
                    .and_then(|e| e.preview.clone().or_else(|| e.texture.clone()))
                {
                    painter.add(egui::Shape::mesh(quad_mesh_reflection(tex.id(), refl, top_alpha)));
                } else {
                    painter.add(egui::Shape::mesh(quad_mesh_solid(
                        refl,
                        Color32::from_rgba_unmultiplied(44, 46, 90, 26),
                    )));
                }
            }
        }

        // 再绘作品本体、景深柔和暗化、玻璃外框与平滑悬停流光描边
        for &index in &back_to_front {
            let Some(quad) = tiles[index].screen_quad(&camera, rect) else { continue; };
            let depth = tiles[index].view_depth(&camera);
            let rel_far = ((depth - min_depth) / 1400.0).clamp(0.0, 1.0);
            let focus_w = if visual_focus == Some(index) {
                self.gallery_carousel.zoom * if focus_prev.is_some() { focus_sw } else { 1.0 }
            } else if focus_prev == Some(index) {
                self.gallery_carousel.zoom * (1.0 - focus_sw)
            } else {
                0.0
            }
            .clamp(0.0, 1.0);
            let focused = focus_w > 0.35;
            let hover_w = self.gallery_carousel.hover_weight(index).clamp(0.0, 1.0);
            let highlight_w = focus_w.max(hover_w);

            // 非聚焦时，远景作品随距离柔和压暗，悬停/聚焦权重平滑提亮
            let base_dim = (1.0 - rel_far * 0.34).clamp(0.55, 1.0);
            let dim = base_dim + (1.0 - base_dim) * highlight_w;
            // 若正在聚焦或拉镜退回星环，其余背景画随 zoom 平滑退隐 / 回亮（零硬切）
            let is_focus_actor = visual_focus == Some(index) || focus_prev == Some(index);
            let focus_dim = if visual_focus.is_some() && !is_focus_actor {
                (1.0 - self.gallery_carousel.zoom * 0.52).clamp(0.38, 1.0)
            } else {
                1.0
            };
            let lum = (255.0 * dim * focus_dim).round().clamp(90.0, 255.0) as u8;
            let tint = Color32::from_rgb(lum, lum, (lum as u16 + 6).min(255) as u8);

            // 背后柔影（把画片从星空中托起来）
            let shadow_quad = quad.map(|p| p + egui::vec2(0.0, 10.0 + 3.0 * hover_w));
            let shadow_alpha = (78.0 + 44.0 * highlight_w).round().clamp(78.0, 128.0) as u8;
            painter.add(egui::Shape::mesh(quad_mesh_solid(
                shadow_quad,
                Color32::from_rgba_unmultiplied(4, 5, 18, shadow_alpha),
            )));

            // 优先使用 GIF 实时动态帧，其次高清预览（聚焦时特别清晰），否则用缩略图
            let (tex_opt, is_video_tile, is_gif_tile, gif_key_to_fetch) =
                if let Some(entry) = self.gallery_items.get(index) {
                    let key = format!("{}:{}", entry.item.job_id, entry.item.asset_id);
                    let is_gif = entry.item.media_type.eq_ignore_ascii_case("image/gif");
                    let is_vid = entry.item.media_type.starts_with("video/");
                    let gif_tex = if is_gif {
                        if let Some(player) = self.gif_players.get_mut(&key) {
                            let now_inst = Instant::now();
                            if player.playing && !player.frames.is_empty() && now_inst >= player.next_advance {
                                player.current = (player.current + 1) % player.frames.len();
                                let delay = player.frames[player.current].1.max(Duration::from_millis(30));
                                player.next_advance = now_inst + delay;
                                ui.ctx().request_repaint();
                            }
                            player.frames.get(player.current).map(|(t, _)| t.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let need_fetch_gif = is_gif
                        && gif_tex.is_none()
                        && (focused || hover_w > 0.35)
                        && !self.requested_assets.contains(&key);
                    let tex = gif_tex.or_else(|| {
                        if focused {
                            entry.preview.clone().or_else(|| entry.texture.clone())
                        } else {
                            entry.texture.clone().or_else(|| entry.preview.clone())
                        }
                    });
                    (
                        tex,
                        is_vid,
                        is_gif,
                        need_fetch_gif.then(|| (entry.item.job_id.clone(), entry.item.asset_id.clone(), key)),
                    )
                } else {
                    (None, false, false, None)
                };
            if let Some((jid, aid, key)) = gif_key_to_fetch {
                self.requested_assets.insert(key);
                self.queue(
                    Section::Gallery,
                    &format!("download:{jid}:{aid}"),
                    ApiCall::DownloadAsset {
                        job_id: jid,
                        asset_id: aid,
                    },
                );
            }
            match tex_opt.clone() {
                Some(texture) => {
                    painter.add(egui::Shape::mesh(quad_mesh_tinted(texture.id(), quad, tint)));
                }
                None => {
                    painter.add(egui::Shape::mesh(quad_mesh_solid(
                        quad,
                        Color32::from_rgba_unmultiplied(30, 32, 68, 220),
                    )));
                    let c = egui::pos2((quad[0].x + quad[3].x) * 0.5, (quad[0].y + quad[3].y) * 0.5);
                    painter.text(c, egui::Align2::CENTER_CENTER, "星图载入中…", egui::FontId::proportional(11.5), theme::FAINT);
                }
            }
            // 动态媒体角标（视频 / 动图）
            if is_video_tile || is_gif_tile {
                let badge_text = if is_video_tile { "▶ 视频" } else { "✦ 动图" };
                let badge_anchor = quad[3] - egui::vec2(8.0, 8.0);
                let badge_rect = egui::Rect::from_min_max(
                    badge_anchor - egui::vec2(52.0, 20.0),
                    badge_anchor,
                );
                painter.rect_filled(
                    badge_rect,
                    egui::CornerRadius::same(7),
                    Color32::from_rgba_unmultiplied(16, 18, 44, 210),
                );
                painter.rect_stroke(
                    badge_rect,
                    egui::CornerRadius::same(7),
                    Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(142, 166, 255, 170),
                    ),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    badge_text,
                    egui::FontId::proportional(10.5),
                    theme::INK,
                );
            }
            // 聚焦态 2.2x 圆形月光放大镜（开启放大镜开关或按住 Alt 时悬停触发）
            let magnifier_active = focused
                && (self.gallery_3d_magnifier || ui.input(|i| i.modifiers.alt));
            if magnifier_active {
                if let (Some(texture), Some(pointer)) = (tex_opt.as_ref(), ui.ctx().pointer_hover_pos()) {
                    let min_x = quad[0].x.min(quad[2].x);
                    let max_x = quad[1].x.max(quad[3].x);
                    let min_y = quad[0].y.min(quad[1].y);
                    let max_y = quad[2].y.max(quad[3].y);
                    let bounds = egui::Rect::from_min_max(egui::pos2(min_x, min_y), egui::pos2(max_x, max_y));
                    if bounds.width() > 24.0 && bounds.height() > 24.0 && bounds.contains(pointer) {
                        let u = ((pointer.x - bounds.left()) / bounds.width()).clamp(0.0, 1.0);
                        let v = ((pointer.y - bounds.top()) / bounds.height()).clamp(0.0, 1.0);
                        let lens_r = 78.0_f32;
                        let zoom_factor = 2.2_f32;
                        let half_du = (lens_r / (bounds.width() * zoom_factor)).clamp(0.02, 0.45);
                        let half_dv = (lens_r / (bounds.height() * zoom_factor)).clamp(0.02, 0.45);
                        let uv_min = egui::pos2((u - half_du).clamp(0.0, 1.0 - 2.0 * half_du), (v - half_dv).clamp(0.0, 1.0 - 2.0 * half_dv));
                        let uv_max = egui::pos2((uv_min.x + 2.0 * half_du).min(1.0), (uv_min.y + 2.0 * half_dv).min(1.0));
                        let lens_rect = egui::Rect::from_center_size(pointer, Vec2::splat(lens_r * 2.0));
                        let uv_rect = egui::Rect::from_min_max(uv_min, uv_max);
                        painter.circle_filled(
                            pointer,
                            lens_r + 5.0,
                            Color32::from_rgba_unmultiplied(12, 14, 34, 180),
                        );
                        painter.image(texture.id(), lens_rect, uv_rect, Color32::WHITE);
                        painter.rect_stroke(
                            lens_rect,
                            egui::CornerRadius::same(12),
                            Stroke::new(2.0_f32, theme::ACCENT),
                            egui::StrokeKind::Outside,
                        );
                        painter.line_segment(
                            [pointer - egui::vec2(7.0, 0.0), pointer + egui::vec2(7.0, 0.0)],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(244, 242, 255, 160)),
                        );
                        painter.line_segment(
                            [pointer - egui::vec2(0.0, 7.0), pointer + egui::vec2(0.0, 7.0)],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(244, 242, 255, 160)),
                        );
                    }
                }
            }

            // 玻璃外沿与 hover_weight 驱动的平滑流光发光描边
            let (width, color) = if focused {
                (2.2_f32, theme::ACCENT)
            } else {
                let base_a = 72.0 * dim * focus_dim;
                let a = (base_a + (248.0 - base_a) * hover_w).round().clamp(0.0, 255.0) as u8;
                let r = (228.0 + (theme::LAVENDER.r() as f32 - 228.0) * hover_w).round() as u8;
                let g = (224.0 + (theme::LAVENDER.g() as f32 - 224.0) * hover_w).round() as u8;
                let b = (255.0 + (theme::LAVENDER.b() as f32 - 255.0) * hover_w).round() as u8;
                (1.0 + 0.85 * hover_w, Color32::from_rgba_unmultiplied(r, g, b, a))
            };
            if highlight_w > 0.08 {
                let glow_col = if focused { theme::ACCENT } else { theme::LAVENDER };
                let glow = Color32::from_rgba_unmultiplied(
                    glow_col.r(),
                    glow_col.g(),
                    glow_col.b(),
                    (58.0 * highlight_w) as u8,
                );
                for pair in [(0usize, 1usize), (1, 3), (3, 2), (2, 0)] {
                    painter.line_segment([quad[pair.0], quad[pair.1]], Stroke::new(width + 3.2, glow));
                }
            }
            for pair in [(0usize, 1usize), (1, 3), (3, 2), (2, 0)] {
                painter.line_segment([quad[pair.0], quad[pair.1]], Stroke::new(width, color));
            }
            // 顶边极细月白反光线
            painter.line_segment(
                [quad[0], quad[1]],
                Stroke::new(
                    1.2_f32,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (70.0 + 108.0 * highlight_w) as u8),
                ),
            );
            // 悬停或聚焦时平滑点亮左上角四芒星与底部图注
            if highlight_w > 0.08 {
                let star_col = Color32::from_rgba_unmultiplied(
                    theme::LAVENDER.r(),
                    theme::LAVENDER.g(),
                    theme::LAVENDER.b(),
                    (255.0 * highlight_w) as u8,
                );
                theme::sparkle(&painter, quad[0] + egui::vec2(10.0, 10.0), 4.0 + 1.8 * highlight_w, star_col);
                if let Some(entry) = self.gallery_items.get(index) {
                    let caption = entry.item.model.clone().unwrap_or_else(|| media_type_label(&entry.item.media_type).to_owned());
                    let dim_str = match (entry.item.width, entry.item.height) {
                        (Some(w), Some(h)) => format!("{caption} · {w}×{h}"),
                        _ => caption,
                    };
                    painter.text(
                        egui::pos2(quad[2].x + 2.0, quad[2].y + 12.0),
                        egui::Align2::LEFT_TOP,
                        dim_str,
                        egui::FontId::proportional(11.0),
                        Color32::from_rgba_unmultiplied(226, 224, 255, (235.0 * highlight_w) as u8),
                    );
                }
            }
        }

        // ---- 4. 顶部悬浮 3D 阵型与巡展控制条 ----
        let hud_rect = egui::Rect::from_min_size(rect.min + egui::vec2(14.0, 12.0), Vec2::new(rect.width() - 28.0, 34.0));
        let mut hud_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(hud_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hud_ui.spacing_mut().item_spacing.x = 6.0;
        for formation in crate::gallery3d::Formation::ALL {
            let active = self.gallery_carousel.formation == formation;
            if theme::pill_button(&mut hud_ui, formation.label(), active, Vec2::new(66.0, 26.0)).clicked() {
                self.gallery_carousel.set_formation(formation);
            }
        }
        hud_ui.add_space(4.0);
        if self.gallery_carousel.focus.is_some() {
            if theme::pill_button(&mut hud_ui, "← 返回总览", true, Vec2::new(88.0, 26.0)).clicked() {
                self.gallery_carousel.blur();
            }
            if theme::pill_button(
                &mut hud_ui,
                if self.gallery_3d_magnifier { "放大镜 2.2x ✓" } else { "放大镜 2.2x" },
                self.gallery_3d_magnifier,
                Vec2::new(98.0, 26.0),
            )
            .on_hover_text("开启后悬停聚焦作品可 2.2 倍局部细看（也可随时按住 Alt 临时触发）")
            .clicked()
            {
                self.gallery_3d_magnifier = !self.gallery_3d_magnifier;
            }
        } else if theme::pill_button(
            &mut hud_ui,
            if self.gallery_carousel.auto_orbit { "停止巡展" } else { "自动巡展" },
            self.gallery_carousel.auto_orbit,
            Vec2::new(72.0, 26.0),
        )
        .clicked()
        {
            self.gallery_carousel.auto_orbit = !self.gallery_carousel.auto_orbit;
            if self.gallery_carousel.auto_orbit {
                self.gallery_carousel.blur();
            }
        }
        hud_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let hint = if let Some(idx) = self.gallery_carousel.focus {
                format!("Esc 返回总览 · ←/→ 滑轨切图 · {}/{}", idx + 1, count)
            } else {
                format!("拖动甩转 · 滚轮/方向键翻页 · 点画推镜 · {} 件", count)
            };
            ui.label(RichText::new(hint).size(11.0).color(Color32::from_rgba_unmultiplied(198, 200, 236, 215)));
        });

        // ---- 4b. 聚焦态左右丝滑切图悬浮圆钮（随 panel_alpha 渐显渐隐）----
        let mut focus_step_click: i32 = 0;
        if panel_alpha > 0.05 && count > 1 && self.gallery_carousel.visual_focus().is_some() {
            let active_idx = self.gallery_carousel.visual_focus().unwrap_or(0);
            let can_prev = active_idx > 0;
            let can_next = active_idx + 1 < count;
            let interactive = self.gallery_carousel.focus.is_some() && panel_alpha > 0.2;
            for (btn_rect, enabled, glyph, dir, id_salt) in [
                (focus_nav_left, can_prev, "‹", -1i32, "g3d_focus_prev"),
                (focus_nav_right, can_next, "›", 1i32, "g3d_focus_next"),
            ] {
                if !enabled {
                    continue;
                }
                let sense = if interactive { egui::Sense::click() } else { egui::Sense::hover() };
                let btn_resp = ui.interact(btn_rect, ui.id().with(id_salt), sense);
                let hov = interactive && btn_resp.hovered();
                let fill_a = ((if hov { 220.0 } else { 155.0 }) * panel_alpha).round() as u8;
                let edge_a = ((if hov { 210.0 } else { 105.0 }) * panel_alpha).round() as u8;
                let text_a = (245.0 * panel_alpha).round() as u8;
                painter.circle_filled(
                    btn_rect.center(),
                    20.0,
                    Color32::from_rgba_unmultiplied(32, 32, 74, fill_a),
                );
                painter.circle_stroke(
                    btn_rect.center(),
                    20.0,
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(228, 224, 255, edge_a)),
                );
                painter.text(
                    btn_rect.center() + egui::vec2(0.0, -1.0),
                    egui::Align2::CENTER_CENTER,
                    glyph,
                    egui::FontId::proportional(24.0),
                    Color32::from_rgba_unmultiplied(244, 242, 255, text_a),
                );
                if hov {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if interactive && btn_resp.clicked() {
                    focus_step_click = dir;
                }
            }
        }

        // ---- 5. 聚焦态右侧月光琉璃详情浮卡（平滑渐显滑入 / 渐隐滑出 / 切图柔动效）----
        let mut edit_3d_target: Option<(String, String, Option<String>, Option<String>)> = None;
        let mut delete_3d_target: Option<(String, String)> = None;
        let mut fav_3d_target: Option<String> = None;
        if let Some(index) = self.gallery_carousel.visual_focus() {
            if panel_alpha > 0.01 {
                if let Some(entry) = self.gallery_items.get(index) {
                    let item = entry.item.clone();
                    let sw = self.gallery_carousel.focus_switch_progress();
                    let sw_dir = self.gallery_carousel.focus_switch_dir();
                    let slide_x = 28.0 * (1.0 - panel_alpha) + sw_dir * 10.0 * (1.0 - sw);
                    let card_alpha = (panel_alpha * (0.45 + 0.55 * sw)).clamp(0.0, 1.0);
                    let panel_h = 304.0;
                    let panel = egui::Rect::from_min_size(
                        egui::pos2(rect.right() - panel_w - 18.0 + slide_x, rect.center().y - panel_h * 0.5),
                        egui::vec2(panel_w, panel_h),
                    );
                    painter.rect_filled(
                        panel,
                        egui::CornerRadius::same(14),
                        Color32::from_rgba_unmultiplied(20, 20, 48, (236.0 * panel_alpha).round() as u8),
                    );
                    painter.rect_stroke(
                        panel,
                        egui::CornerRadius::same(14),
                        Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(216, 210, 255, (86.0 * panel_alpha).round() as u8),
                        ),
                        egui::StrokeKind::Inside,
                    );
                    painter.line_segment(
                        [egui::pos2(panel.left() + 14.0, panel.top() + 1.0), egui::pos2(panel.right() - 14.0, panel.top() + 1.0)],
                        Stroke::new(
                            1.2_f32,
                            Color32::from_rgba_unmultiplied(255, 255, 255, (110.0 * panel_alpha).round() as u8),
                        ),
                    );

                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(panel.shrink(14.0))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    child.set_opacity(card_alpha);
                    if self.gallery_carousel.focus.is_none() {
                        child.disable();
                    }
                    let ui = &mut child;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("作品详情").size(13.0).strong().color(theme::INK));
                        if count > 1 {
                            ui.label(RichText::new(format!("{}/{}", index + 1, count)).size(10.5).color(FAINT));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("返回总览").clicked() {
                                self.gallery_carousel.blur();
                            }
                            if count > 1 {
                                if ui.add_enabled(index + 1 < count, egui::Button::new("›").small()).clicked() {
                                    focus_step_click = 1;
                                }
                                if ui.add_enabled(index > 0, egui::Button::new("‹").small()).clicked() {
                                    focus_step_click = -1;
                                }
                            }
                        });
                    });
                    ui.add_space(6.0);
                    let model = item.model.clone().unwrap_or_else(|| "未知来源".to_owned());
                    ui.label(RichText::new(model).size(11.5).strong().color(theme::ACCENT));
                    let size_label = match (item.width, item.height) {
                        (Some(w), Some(h)) => format!("{w}×{h}"),
                        _ => "尺寸未知".to_owned(),
                    };
                    ui.label(RichText::new(format!("{} · {}", size_label, gallery_created_at(&item.created_at))).size(10.0).color(FAINT));
                    ui.add_space(8.0);
                    let prompt = item.prompt.clone().unwrap_or_default();
                    egui::ScrollArea::vertical().id_salt("g3d_prompt").max_height(88.0).show(ui, |ui| {
                        ui.label(RichText::new(if prompt.trim().is_empty() { "（没有记录提示词）" } else { prompt.as_str() }).size(10.5).color(MUTED));
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        if ui.small_button("查看大图").clicked() {
                            self.gallery_lightbox_crossfade.reset();
                            self.gallery_fullscreen = true;
                        }
                        if ui.small_button("下载").clicked() {
                            let file_name = format!("{}.{}", item.asset_id, media_extension(&item.media_type));
                            if let Some(dest) = rfd::FileDialog::new().set_file_name(file_name).save_file() {
                                self.request_gallery_asset(false, Some(dest));
                            }
                        }
                        if ui.small_button("复制 Prompt").clicked() && !prompt.trim().is_empty() {
                            ui.ctx().copy_text(prompt.clone());
                        }
                        if ui.small_button("再次生成").clicked() && !prompt.trim().is_empty() {
                            self.image_prompt = prompt.clone();
                            self.image_model = item.model.clone().unwrap_or_default();
                            self.selected = Section::CloudImage;
                        }
                        if ui.small_button("继续编辑").clicked() {
                            edit_3d_target = Some((
                                item.job_id.clone(),
                                item.asset_id.clone(),
                                (!prompt.trim().is_empty()).then(|| prompt.clone()),
                                item.model.clone(),
                            ));
                        }
                        let fav_label = if item.favorite { "已收藏" } else { "收藏" };
                        if ui.small_button(fav_label).clicked() {
                            fav_3d_target = Some(item.asset_id.clone());
                        }
                        if ui.small_button("删除").clicked() {
                            delete_3d_target = Some((item.job_id.clone(), item.asset_id.clone()));
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(RichText::new("点空白处或按 Esc 平滑退回星环总览").size(9.5).color(FAINT));
                }
            }
        }
        if focus_step_click != 0 && count > 1 {
            self.gallery_carousel.step(focus_step_click, count);
            let next_idx = self
                .gallery_carousel
                .visual_focus()
                .unwrap_or_else(|| self.gallery_carousel.scroll_target.round().clamp(0.0, (count.saturating_sub(1)) as f32) as usize);
            self.gallery_selected = next_idx;
            self.queue_gallery_thumbnail(next_idx);
            self.queue_gallery_preview(next_idx);
        }
        // 优先毫秒秒出缩略图（聚焦画最先），待聚焦画已显示后再静默后台升级 1280px 超清，绝不阻塞首屏
        if let Some(vf) = self.gallery_carousel.visual_focus() {
            self.queue_gallery_thumbnail(vf);
        }
        for &index in back_to_front.iter().rev() {
            self.queue_gallery_thumbnail(index);
        }
        if let Some(vf) = self.gallery_carousel.visual_focus() {
            if self.gallery_items.get(vf).is_some_and(|e| e.texture.is_some()) {
                self.queue_gallery_preview(vf);
            }
        }
        if let Some((jid, aid, prm, mdl)) = edit_3d_target {
            self.continue_editing_asset(&jid, &aid, prm, mdl);
        }
        if let Some(aid) = fav_3d_target {
            self.queue(Section::Gallery, "gallery_favorite", ApiCall::GalleryFavorite { asset_id: aid });
        }
        if let Some(target) = delete_3d_target {
            self.confirm_delete = Some(target);
        }
    }

    /// 图库右侧详情：大图 + 元信息 + 操作。
    ///
    /// 参考实现里这块是中间的大画布，可以缩放/全屏。这里先做到「看得清 + 能动手」，
    /// 缩放留给全屏窗口去做。
    fn draw_gallery_detail(&mut self, ui: &mut egui::Ui, open_fullscreen: &mut bool) {
        let mut detail_step: isize = 0;
        let total = self.gallery_items.len();
        let now = ui.ctx().input(|i| i.time);
        theme::glass_card().show(ui, |ui| {
            let Some(entry) = self.gallery_items.get(self.gallery_selected) else {
                ui.label(RichText::new("选择一张作品查看详情").size(12.0).color(FAINT));
                return;
            };
            let item = entry.item.clone();
            let texture = entry.preview.clone().or_else(|| entry.texture.clone());
            ui.horizontal(|ui| {
                ui.label(RichText::new("作品详情").size(13.0).strong().color(TEXT));
                if total > 1 {
                    ui.label(
                        RichText::new(format!("{}/{}", self.gallery_selected + 1, total))
                            .size(10.5)
                            .color(FAINT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("下一张 ›").clicked() {
                            detail_step = 1;
                        }
                        if ui.small_button("‹ 上一张").clicked() {
                            detail_step = -1;
                        }
                    });
                }
            });
            ui.separator();
            // 预览区：按宽度铺满，高度按比例，带 220ms 交叉淡化与方向滑移过渡
            let w = ui.available_width();
            // 高度取「剩余高度的一半」，但给上下限 —— 太小看不清，太大把按钮挤出去。
            let preview_h = (ui.available_height() * 0.5).clamp(160.0, 420.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, preview_h), egui::Sense::click());
            ui.painter().rect_filled(rect, egui::CornerRadius::same(10), Color32::from_rgba_unmultiplied(10, 12, 18, 150));
            if let Some(texture) = texture.as_ref() {
                let clipped = ui.painter().with_clip_rect(rect);
                let bounds = rect.shrink(12.0);
                if self.gallery_detail_crossfade.paint_image(
                    &clipped,
                    bounds,
                    &item.asset_id,
                    texture,
                    now,
                    8,
                ) {
                    ui.ctx().request_repaint();
                }
                let size = texture.size_vec2();
                let scale = ((rect.width() - 24.0) / size.x).min((rect.height() - 24.0) / size.y).max(0.01);
                let image_rect = egui::Rect::from_center_size(rect.center(), size * scale);
                ui.painter().rect_stroke(image_rect, egui::CornerRadius::same(8), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 22)), egui::StrokeKind::Inside);
            } else {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "预览加载中…", egui::FontId::proportional(11.5), FAINT);
            }
            if resp.clicked() {
                *open_fullscreen = true;
            }
            if resp.hovered() {
                ui.painter().rect_stroke(rect, egui::CornerRadius::same(10), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(63, 130, 240, 120)), egui::StrokeKind::Inside);
            }
            ui.add_space(8.0);
            // 元信息
            let model = item.model.clone().unwrap_or_else(|| "未知来源".to_owned());
            ui.label(RichText::new(&model).size(11.5).color(Color32::from_rgb(150, 200, 255)));
            let size_label = match (item.width, item.height) {
                (Some(w), Some(h)) => format!("{w}×{h}"),
                _ => "尺寸未知".to_owned(),
            };
            ui.label(
                RichText::new(format!("{} · {}", size_label, gallery_created_at(&item.created_at)))
                    .size(10.5)
                    .color(FAINT),
            );
            ui.add_space(6.0);
            // 提示词：可选中复制
            let prompt = item.prompt.clone().unwrap_or_default();
            if !prompt.trim().is_empty() {
                egui::ScrollArea::vertical().id_salt("gallery_detail_prompt").max_height(96.0).show(ui, |ui| {
                    ui.label(RichText::new(&prompt).size(11.0).color(MUTED));
                });
                ui.add_space(6.0);
            }
            ui.separator();
            ui.add_space(4.0);
            // 操作行
            let can_edit_ref = item.media_type.starts_with("image/") && !item.media_type.eq_ignore_ascii_case("image/gif");
            let mut continue_edit = false;
            ui.horizontal_wrapped(|ui| {
                if ui.button("查看大图").clicked() {
                    *open_fullscreen = true;
                }
                if ui.button("下载").clicked() {
                    let file_name = format!("{}.{}", item.asset_id, media_extension(&item.media_type));
                    if let Some(dest) = rfd::FileDialog::new().set_file_name(file_name).save_file() {
                        self.request_gallery_asset(false, Some(dest));
                    }
                }
                if ui.button("复制 Prompt").clicked() {
                    if !prompt.trim().is_empty() {
                        ui.ctx().copy_text(prompt.clone());
                    }
                }
                if ui.button("再次生成").clicked() {
                    if !prompt.trim().is_empty() {
                        self.image_prompt = prompt.clone();
                        self.image_model = item.model.clone().unwrap_or_default();
                        self.selected = Section::CloudImage;
                    }
                }
                if can_edit_ref && ui.button("继续编辑").clicked() {
                    continue_edit = true;
                }
                if can_edit_ref && ui.button("局部涂抹重绘").clicked() {
                    let cached_path = self
                        .generated_assets
                        .iter()
                        .find(|a| a.job_id == item.job_id && a.asset_id == item.asset_id)
                        .map(|a| a.temp_path.clone());
                    let (w, h) = texture
                        .as_ref()
                        .map(|t| (t.size()[0], t.size()[1]))
                        .unwrap_or((item.width.unwrap_or(1024) as usize, item.height.unwrap_or(1024) as usize));
                    let title = item
                        .prompt
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| truncate_chars(s.trim(), 24))
                        .unwrap_or_else(|| "作品局部重绘".to_owned());
                    self.inpaint_source_tex = texture.clone();
                    self.inpaint_mask.open_for_image(title, cached_path.clone(), w, h);
                    if cached_path.is_none() {
                        self.inpaint_pending_gallery_key = Some((item.job_id.clone(), item.asset_id.clone()));
                        self.queue(
                            Section::Gallery,
                            &format!("download:{}:{}", item.job_id, item.asset_id),
                            ApiCall::DownloadAsset {
                                job_id: item.job_id.clone(),
                                asset_id: item.asset_id.clone(),
                            },
                        );
                    }
                }
                let fav_label = if item.favorite { "取消收藏" } else { "收藏" };
                if ui.button(fav_label).clicked() {
                    self.queue(Section::Gallery, "gallery_favorite", ApiCall::GalleryFavorite { asset_id: item.asset_id.clone() });
                }
                if ui.button("删除").clicked() {
                    self.confirm_delete = Some((item.job_id.clone(), item.asset_id.clone()));
                }
            });
            if continue_edit {
                self.continue_editing_asset(
                    &item.job_id,
                    &item.asset_id,
                    (!prompt.trim().is_empty()).then(|| prompt.clone()),
                    item.model.clone(),
                );
            }
        });
        if detail_step != 0 && total > 1 {
            let next = ((self.gallery_selected as isize + detail_step).rem_euclid(total as isize)) as usize;
            let next_key = self.gallery_items[next].item.asset_id.clone();
            let next_tex = self.gallery_items[next]
                .preview
                .clone()
                .or_else(|| self.gallery_items[next].texture.clone());
            self.gallery_detail_crossfade.sync_or_trigger(
                &next_key,
                next_tex.as_ref(),
                detail_step as f32,
                now,
            );
            self.gallery_selected = next;
            self.queue_gallery_thumbnail(next);
            self.queue_gallery_preview(next);
        }
    }

    /// 可用于对比的 (profile_id, 显示名) 列表。
    ///
    /// 一个渠道配了多个模型时，每个模型单独算一项 —— 对比的意义正是「同一渠道的不同模型」
    /// 或「不同渠道的同名模型」谁更懂这句话。
    fn compare_candidates(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for profile in &self.profiles {
            if profile.models.is_empty() {
                out.push((profile.id.clone(), format!("{} · (未配模型)", profile.label)));
                continue;
            }
            for model in profile.models.keys() {
                out.push((format!("{}|{}", profile.id, model), format!("{} · {}", profile.label, model)));
            }
        }
        out
    }

    /// 发一次多模型对比：同一提示词并行交给每个选中模型。
    ///
    /// 不做成一个「批量接口」是刻意的：每个模型本来就是一次独立的生成请求，
    /// 失败互不影响，结果也各自进各自的 job。合成一个接口反而要把失败语义重新定义一遍。
    fn launch_compare(&mut self) {
        if self.compare_targets.len() < 2 {
            return;
        }
        let prompt = self.image_prompt.clone();
        if prompt.trim().is_empty() {
            return;
        }
        for (key, _) in self.compare_targets.clone() {
            let (profile_id, model) = match key.split_once('|') {
                Some(pair) => (pair.0.to_owned(), pair.1.to_owned()),
                None => (key.clone(), String::new()),
            };
            let target_profile = self.profiles.iter().find(|p| p.id == profile_id).cloned().unwrap_or_default();
            let resolved_model = if model.is_empty() { target_profile.model.clone() } else { model.clone() };
            let caps = resolved_model_capabilities(&target_profile, &resolved_model);
            let table = effective_size_table(&target_profile, &resolved_model, &caps);
            let mapped_size = if let Some(tiers) = table.get(&self.image_ratio).or_else(|| table.values().next()) {
                tiers.get(&self.image_tier)
                    .or_else(|| ["2K", "1K", "standard"].iter().find_map(|k| tiers.get(*k)))
                    .or_else(|| tiers.values().next())
                    .cloned()
                    .unwrap_or_else(|| "auto".to_owned())
            } else if !caps.sizes.is_empty() {
                caps.sizes.iter()
                    .find(|s| *s == &self.image_size)
                    .or_else(|| caps.sizes.first())
                    .cloned()
                    .unwrap_or_else(|| "auto".to_owned())
            } else if !model.is_empty() {
                self.model_sizes.get(&model).cloned().unwrap_or_else(|| "auto".to_owned())
            } else {
                "auto".to_owned()
            };
            let quality = self.selected_quality(&target_profile, &resolved_model, &caps);
            let output_format = self.selected_output_format(&target_profile, &resolved_model, &caps);
            let request = ImageGenerationRequest {
                profile_id,
                model: resolved_model,
                prompt: prompt.clone(),
                size: mapped_size,
                quality,
                output_format,
                frame_count: None,
                frame_duration_ms: None,
                extra_body: caps.extra_body,
                // 对比时每个模型只要一张：多张会和「多模型」的含义混在一起。
                count: None,
            };
            self.queue(Section::CloudImage, "image_generate", ApiCall::GenerateImage(request));
        }
    }

    /// 把当前画廊里最近的几张作品摆到画布上。
    ///
    /// 这是「画布」与「图库」之间最关键的一条通路：没有它，画布永远是空的。
    /// 为画布节点要一张缩略图。
    ///
    /// ★ 与图库的缩略图请求**分开**：图库翻页会清空 `gallery_items`，
    ///   而画布上的作品不该因此掉图。两边各存各的缓存，键都是 asset_id。
    fn queue_canvas_texture(&mut self, asset_id: &str) {
        if self.canvas_textures.contains_key(asset_id) || !self.canvas_texture_requested.insert(asset_id.to_owned()) {
            return;
        }
        // 需要 job_id 才能请求；从图库里找。找不到就先不发 —— 宁可空着，也不要发一个错请求。
        let Some(entry) = self.gallery_items.iter().find(|e| e.item.asset_id == asset_id) else {
            self.canvas_texture_requested.remove(asset_id);
            return;
        };
        self.queue(
            Section::ComfyUi,
            &format!("canvas_texture:{asset_id}"),
            ApiCall::GalleryThumbnail {
                job_id: entry.item.job_id.clone(),
                asset_id: asset_id.to_owned(),
                edge: Some(512),
            },
        );
    }

    /// 按明确的 `(job_id, asset_id)` 去重排队下载画布纹理（供设计画板未命中节点异步补图）。
    fn queue_canvas_texture_pair(&mut self, job_id: &str, asset_id: &str) {
        let jid = job_id.trim();
        let aid = asset_id.trim();
        if jid.is_empty() || aid.is_empty() {
            return;
        }
        let full_key = format!("{jid}:{aid}");
        if self.canvas_textures.contains_key(&full_key)
            || self.canvas_textures.contains_key(aid)
            || !self.canvas_texture_requested.insert(full_key.clone())
        {
            return;
        }
        self.queue(
            Section::Canvas,
            &format!("canvas_texture:{full_key}"),
            ApiCall::GalleryThumbnail {
                job_id: jid.to_owned(),
                asset_id: aid.to_owned(),
                edge: Some(512),
            },
        );
    }

    /// 标记画布有改动；真正的推送由 `pump_canvas_push` 在静默 600ms 后发出。
    fn mark_canvas_dirty(&mut self) {
        self.canvas_dirty = true;
        self.canvas_push_due = Some(Instant::now() + Duration::from_millis(600));
    }

    /// 每帧调一次：到点了就把画布推给 Core。
    fn pump_canvas_push(&mut self) {
        let Some(due) = self.canvas_push_due else { return };
        if Instant::now() < due {
            return;
        }
        self.canvas_push_due = None;
        if let Err(reason) = crate::canvas::validate_for_push(&self.canvas_doc) {
            // 本地先挡：Core 的报错只会说「第 N 个节点」，指不到是哪个。
            self.results.insert(
                "canvas_push".to_owned(),
                ResultView {
                    tone: ERR,
                    status: "画布没推出去".to_owned(),
                    body: Some(serde_json::json!({ "data": { "message": reason } })),
                },
            );
            return;
        }
        self.canvas_sequence += 1;
        let payload = crate::canvas::push_payload(&self.canvas_doc, "native-desktop", self.canvas_sequence);
        self.queue(
            Section::ComfyUi,
            "canvas_push",
            ApiCall::CanvasPush { session: "default".to_owned(), payload },
        );
        // 推完之后顺手拉一次摘要：让用户看到「模型现在看到的是什么」。
        self.queue(
            Section::ComfyUi,
            "canvas_digest",
            ApiCall::CanvasDigest { session: "default".to_owned() },
        );
    }

    fn place_recent_on_canvas(&mut self) {
        let picks: Vec<(String, String)> = self
            .gallery_items
            .iter()
            .take(12)
            .map(|entry| (entry.item.asset_id.clone(), entry.item.prompt.clone().unwrap_or_default()))
            .collect();
        let mut placed = 0usize;
        for (asset_id, prompt) in picks {
            // 已经在画布上的不重复放。
            if self.canvas_doc.items.iter().any(|item| item.gallery_id.as_deref() == Some(asset_id.as_str())) {
                continue;
            }
            // 简单栅格摆放：每行 4 个，间距 260×300。
            let index = placed;
            let col = (index % 4) as f32;
            let row = (index / 4) as f32;
            self.canvas_doc.add(crate::canvas::CanvasItem {
                id: format!("gallery-{asset_id}"),
                kind: crate::canvas::CanvasKind::Image,
                pos: egui::vec2(col * 260.0, row * 300.0),
                size: egui::vec2(240.0, 240.0),
                z: 0,
                texture: None,
                gallery_id: Some(asset_id.clone()),
                label: prompt,
                selected: false,
            });
            // 放上画布就去要缩略图 —— 空框的画布没有意义。
            self.queue_canvas_texture(&asset_id);
            placed += 1;
        }
    }

    fn draw_cloud_image(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        if width < 900.0 {
            ui.vertical(|ui| {
                self.draw_cloud_image_controls(ui, true);
                ui.add_space(8.0);
                self.draw_generated_assets(ui);
            });
            return;
        }
        let height = ui.available_height();
        let content_width = ui.available_width();
        let rail_width = 212.0f32;
        let side_full = 304.0f32;
        let side_width = (side_full * self.cloud_drawer_anim).round();
        let side_gap = if side_width > 6.0 { 8.0 } else { 0.0 };

        ui.horizontal_top(|ui| {
            // ── 左栏：最近作品缩略图 ──
            ui.allocate_ui_with_layout(Vec2::new(rail_width, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card_show(ui, |ui| {
                    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.label(RichText::new("最近作品").size(13.0).strong().color(TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("{}", self.gallery_items.len())).size(11.0).color(FAINT));
                        });
                    });
                    ui.separator();
                    ui.add_space(4.0);
                    if self.gallery_loading { ui.label(RichText::new("正在同步…").small().color(MUTED)); }
                    let mut chosen = None;
                    let mut chosen_secondary = None;
                    let cell = 76.0f32;
                    let gap = 6.0f32;
                    let available = ui.available_width().max(cell);
                    let columns = ((available + gap) / (cell + gap)).floor().max(1.0) as usize;
                    let side = ((available - gap * (columns as f32 - 1.0)) / columns as f32).max(40.0);
                    let active_b = self.resolved_split_secondary();
                    egui::ScrollArea::vertical().max_height(ui.available_height()).show(ui, |ui| {
                        let mut index = 0usize;
                        while index < self.gallery_items.len() {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for offset in 0..columns {
                                    let i = index + offset;
                                    if i >= self.gallery_items.len() { break; }
                                    let selected = self.gallery_selected == i;
                                    let is_b = self.split_compare && active_b == Some(i);
                                    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), egui::Sense::click());
                                    let hov = theme::hover_progress(ui.ctx(), ("thumb_hover", i), response.hovered());
                                    let sel = theme::hover_progress(ui.ctx(), ("thumb_sel", i), selected);
                                    let rect = egui::Rect::from_center_size(rect.center() + egui::vec2(0.0, -1.5 * hov), rect.size() * (1.0 + 0.02 * hov));
                                    let painter = ui.painter();
                                    let radius = egui::CornerRadius::same(8);
                                    if hov > 0.01 {
                                        painter.rect_filled(rect.expand(3.0), egui::CornerRadius::same(11), Color32::from_rgba_unmultiplied(0, 0, 0, (34.0 * hov) as u8));
                                    }
                                    painter.rect_filled(rect, radius, theme::GLASS_LO);
                                    if let Some(texture) = self.gallery_items[i].texture.clone() {
                                        let size = texture.size_vec2();
                                        let short = size.x.min(size.y).max(1.0);
                                        let uv = egui::Rect::from_min_max(
                                            egui::pos2((size.x - short) * 0.5 / size.x, (size.y - short) * 0.5 / size.y),
                                            egui::pos2((size.x + short) * 0.5 / size.x, (size.y + short) * 0.5 / size.y),
                                        );
                                        ui.painter().image(texture.id(), rect, uv, Color32::WHITE);
                                    } else if self.gallery_items[i].thumbnail_loading {
                                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "…", egui::FontId::proportional(14.0), FAINT);
                                    }
                                    if sel > 0.01 {
                                        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0_f32, Color32::from_rgba_unmultiplied(theme::ACCENT.r(), theme::ACCENT.g(), theme::ACCENT.b(), (255.0 * sel) as u8)), egui::StrokeKind::Inside);
                                        ui.painter().rect_stroke(rect.expand(2.0 + 2.0 * sel), egui::CornerRadius::same(10), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(theme::LAVENDER.r(), theme::LAVENDER.g(), theme::LAVENDER.b(), (86.0 * sel) as u8)), egui::StrokeKind::Outside);
                                    } else if is_b {
                                        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0_f32, theme::LAVENDER), egui::StrokeKind::Inside);
                                    } else if hov > 0.01 {
                                        ui.painter().rect_stroke(rect, radius, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(theme::LAVENDER.r(), theme::LAVENDER.g(), theme::LAVENDER.b(), (140.0 * hov) as u8)), egui::StrokeKind::Inside);
                                    }
                                    if self.split_compare && (selected || is_b) {
                                        let badge = egui::Rect::from_min_size(rect.min + egui::vec2(4.0, 4.0), Vec2::new(18.0, 16.0));
                                        ui.painter().rect_filled(badge, egui::CornerRadius::same(5), if selected { theme::ACCENT } else { theme::VIOLET });
                                        ui.painter().text(badge.center(), egui::Align2::CENTER_CENTER, if selected { "A" } else { "B" }, egui::FontId::proportional(10.0), Color32::WHITE);
                                    }
                                    if response.clicked() {
                                        if self.split_compare && ui.input(|inp| inp.modifiers.shift) {
                                            chosen_secondary = Some(i);
                                        } else {
                                            chosen = Some(i);
                                        }
                                    }
                                    let item = &self.gallery_items[i].item;
                                    let tooltip = match (item.width, item.height) {
                                        (Some(w), Some(h)) => format!("{} · {}×{} · {}{}", media_type_label(&item.media_type), w, h, gallery_created_at(&item.created_at), if self.split_compare { "（Shift+点击设为对比图 B）" } else { "" }),
                                        _ => format!("{} · {}", media_type_label(&item.media_type), gallery_created_at(&item.created_at)),
                                    };
                                    response.on_hover_text(tooltip);
                                }
                            });
                            ui.add_space(gap);
                            index += columns;
                        }
                        if self.gallery_items.is_empty() && !self.gallery_loading {
                            ui.add_space(40.0);
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new("还没有作品").size(12.0).color(FAINT));
                            });
                        }
                    });
                    if let Some(index) = chosen {
                        if index != self.gallery_selected {
                            self.gallery_selected = index;
                            self.preview_zoom = 1.0;
                            self.preview_pan = egui::Vec2::ZERO;
                            self.queue_gallery_thumbnail(index);
                            self.queue_gallery_preview(index);
                        }
                    }
                    if let Some(index) = chosen_secondary {
                        self.split_secondary = Some(index);
                        self.queue_gallery_thumbnail(index);
                        self.queue_gallery_preview(index);
                    }
                });
            });
            ui.add_space(8.0);

            // ── 中栏：玄青暗房主画布 + 悬浮提示词琉璃浮岛 ──
            let preview_width = (content_width - rail_width - side_width - 8.0 - side_gap).max(320.0);
            let selected_entry = self.gallery_items.get(self.gallery_selected);
            let preview = selected_entry
                .and_then(|entry| entry.preview.clone().or_else(|| entry.texture.clone()));
            let preview_is_hd = selected_entry.is_some_and(|entry| entry.preview.is_some());
            if selected_entry.is_some() && !preview_is_hd {
                self.queue_gallery_preview(self.gallery_selected);
            }
            // 分屏对比时确保副图也预加载高清预览
            let split_b_idx = self.resolved_split_secondary();
            if self.split_compare {
                if let Some(bi) = split_b_idx {
                    if self.gallery_items.get(bi).is_some_and(|e| e.preview.is_none()) {
                        self.queue_gallery_preview(bi);
                    }
                }
            }
            let preview_b = split_b_idx.and_then(|bi| {
                self.gallery_items
                    .get(bi)
                    .and_then(|entry| entry.preview.clone().or_else(|| entry.texture.clone()))
            });

            ui.allocate_ui_with_layout(Vec2::new(preview_width, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card_show(ui, |ui| {
                    let generating = self.jobs.values().any(|job| !is_terminal_job_state(&job.state));
                    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.label(RichText::new("成品预览").size(13.0).strong().color(TEXT));
                        if generating {
                            ui.add_space(10.0);
                            let pulse = ((ui.ctx().input(|i| i.time) * 3.4).sin() * 0.5 + 0.5) as f32;
                            let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot_r.center(), 4.0 + pulse * 1.6, theme::LAVENDER);
                            ui.label(RichText::new("正在云端生成中…").size(11.5).color(theme::ACCENT));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let drawer_lbl = if self.cloud_drawer_open { "收起参数" } else { "展开参数" };
                            if theme::pill_button(ui, drawer_lbl, !self.cloud_drawer_open, Vec2::new(72.0, 24.0)).clicked() {
                                self.cloud_drawer_open = !self.cloud_drawer_open;
                            }
                            ui.add_space(4.0);
                            if theme::pill_button(ui, "词韵星盘", self.cloud_star_drawer, Vec2::new(72.0, 24.0)).clicked() {
                                self.cloud_star_drawer = !self.cloud_star_drawer;
                            }
                            ui.add_space(4.0);
                            let can_split = self.gallery_items.len() >= 2;
                            if ui.add_enabled_ui(can_split, |ui| {
                                theme::pill_button(ui, "分屏对比", self.split_compare && can_split, Vec2::new(72.0, 24.0))
                            }).inner.clicked() {
                                self.split_compare = !self.split_compare;
                            }
                            ui.add_space(4.0);
                            if preview.is_some() && ui.small_button("全屏").clicked() {
                                self.gallery_fullscreen = true;
                            }
                            if self.gallery_loading {
                                ui.label(RichText::new("同步中").size(11.0).color(theme::PENDING));
                            } else if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                                ui.label(RichText::new(format!("{} · {}", media_type_label(&entry.item.media_type), gallery_created_at(&entry.item.created_at))).size(11.0).color(FAINT));
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(6.0);

                    // 预留底部悬浮提示词浮岛与外阴影呼吸边距，确保圆角底边完整露出
                    let dock_h = 108.0_f32;
                    let has_session_assets = !self.generated_assets.is_empty();
                    let extra_assets_h = if has_session_assets { 156.0 } else { 0.0 };
                    let canvas_h = (height - 114.0 - dock_h - extra_assets_h).max(190.0);
                    let canvas_w = ui.available_width();
                    let (canvas_rect, canvas_response) = ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::click_and_drag());
                    // 玄青暗房底：近中性深墨，绝不带偏画作色彩
                    ui.painter().rect_filled(canvas_rect, egui::CornerRadius::same(12), Color32::from_rgba_unmultiplied(10, 11, 20, 224));
                    ui.painter().rect_stroke(canvas_rect, egui::CornerRadius::same(12), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(212, 208, 255, 28)), egui::StrokeKind::Inside);

                    if self.split_compare && preview.is_some() && preview_b.is_some() {
                        self.draw_split_compare_canvas(
                            ui,
                            canvas_rect,
                            &canvas_response,
                            preview.as_ref().unwrap(),
                            preview_b.as_ref().unwrap(),
                            split_b_idx.unwrap_or(0),
                        );
                    } else if let Some(texture) = preview {
                        let size = texture.size_vec2();
                        let fit = ((canvas_rect.width() - 40.0) / size.x).min((canvas_rect.height() - 36.0) / size.y).max(0.01);
                        if canvas_response.hovered() && !self.cloud_star_drawer {
                            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.01 {
                                let old_zoom = self.preview_zoom;
                                let factor = (1.0 + scroll * 0.0018).clamp(0.9, 1.1);
                                let new_zoom = (old_zoom * factor).clamp(0.25, 8.0);
                                if (new_zoom - old_zoom).abs() > f32::EPSILON {
                                    let center = canvas_rect.center() + self.preview_pan;
                                    if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                                        let ratio = 1.0 - new_zoom / old_zoom;
                                        self.preview_pan += (pointer - center) * ratio;
                                    }
                                    self.preview_zoom = new_zoom;
                                }
                            }
                        }
                        if canvas_response.dragged() && self.preview_zoom > 1.0 && !self.cloud_star_drawer {
                            self.preview_pan += canvas_response.drag_delta();
                        }
                        let drawn = size * fit * self.preview_zoom;
                        let image_rect = egui::Rect::from_center_size(canvas_rect.center() + self.preview_pan, drawn);
                        for (spread, alpha) in [(7.0f32, 72u8), (3.0, 44), (1.0, 28)] {
                            ui.painter().rect_filled(image_rect.expand(spread), egui::CornerRadius::same(10 + spread as u8), Color32::from_rgba_unmultiplied(4, 6, 16, alpha));
                        }
                        let clipped = ui.painter().with_clip_rect(canvas_rect.intersect(ui.clip_rect()));
                        clipped.image(texture.id(), image_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                        if self.preview_zoom <= 1.02 {
                            ui.painter().rect_stroke(image_rect, egui::CornerRadius::same(10), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)), egui::StrokeKind::Inside);
                        }
                        if (self.preview_zoom - 1.0).abs() > 0.01 || self.preview_pan.length() > 0.5 {
                            let chip = egui::Rect::from_min_size(
                                egui::pos2(canvas_rect.right() - 96.0, canvas_rect.bottom() - 32.0),
                                Vec2::new(84.0, 24.0),
                            );
                            let resp = ui.interact(chip, ui.id().with("preview_fit"), egui::Sense::click());
                            ui.painter().rect_filled(chip, egui::CornerRadius::same(6), Color32::from_rgba_unmultiplied(18, 22, 36, 226));
                            ui.painter().text(chip.center(), egui::Align2::CENTER_CENTER, format!("适应窗口 {}%", (self.preview_zoom * 100.0).round() as i32), egui::FontId::proportional(10.5), Color32::from_rgb(208, 214, 236));
                            if resp.clicked() {
                                self.preview_zoom = 1.0;
                                self.preview_pan = egui::Vec2::ZERO;
                            }
                        }
                    } else {
                        let msg = if self.gallery_loading { "正在读取最近作品…" } else { "在下方浮岛输入画面描述，开启第一幅创作" };
                        ui.painter().text(canvas_rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(12.5), FAINT);
                    }

                    // 侧滑「词韵星盘」灵感抽屉（叠在画布右侧，无需离开生图页）
                    if self.cloud_star_drawer {
                        self.draw_star_inspiration_drawer(ui, canvas_rect);
                    }

                    ui.add_space(8.0);
                    // 底部悬浮提示词琉璃浮岛（永远可视、零滚动一键生成）
                    self.draw_cloud_prompt_dock(ui);

                    if has_session_assets {
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical().id_salt("cloud_gen_assets").max_height(150.0).show(ui, |ui| {
                            self.draw_generated_assets(ui);
                        });
                    }
                });
            });

            // ── 右栏：可平滑收起的轻盈「画笔参数抽屉」──
            if side_width > 40.0 {
                ui.add_space(side_gap);
                ui.allocate_ui_with_layout(Vec2::new(side_width, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                    self.draw_cloud_image_controls(ui, false);
                });
            }
        });
        self.draw_gallery_fullscreen(ui.ctx());
    }

    fn resolved_split_secondary(&self) -> Option<usize> {
        let len = self.gallery_items.len();
        if len < 2 {
            return None;
        }
        if let Some(b) = self.split_secondary {
            if b < len && b != self.gallery_selected {
                return Some(b);
            }
        }
        Some(if self.gallery_selected + 1 < len { self.gallery_selected + 1 } else { 0 })
    }

    /// 互动式双图分屏对比拉杆（Before / After Split Slider）。
    fn draw_split_compare_canvas(
        &mut self,
        ui: &mut egui::Ui,
        canvas_rect: egui::Rect,
        canvas_response: &egui::Response,
        tex_a: &egui::TextureHandle,
        tex_b: &egui::TextureHandle,
        idx_b: usize,
    ) {
        let sa = tex_a.size_vec2();
        let fit = ((canvas_rect.width() - 40.0) / sa.x).min((canvas_rect.height() - 44.0) / sa.y).max(0.01);
        let stage = egui::Rect::from_center_size(canvas_rect.center(), sa * fit);

        if (canvas_response.dragged() || canvas_response.clicked()) && !self.cloud_star_drawer {
            if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                let ratio = ((pointer.x - stage.left()) / stage.width().max(1.0)).clamp(0.06, 0.94);
                self.split_ratio = ratio;
            }
        }
        let split_x = stage.left() + stage.width() * self.split_ratio;
        let left_rect = egui::Rect::from_min_max(stage.left_top(), egui::pos2(split_x, stage.bottom()));
        let right_rect = egui::Rect::from_min_max(egui::pos2(split_x, stage.top()), stage.right_bottom());

        // 投影底
        for (spread, alpha) in [(6.0f32, 68u8), (2.0, 38)] {
            ui.painter().rect_filled(stage.expand(spread), egui::CornerRadius::same(10 + spread as u8), Color32::from_rgba_unmultiplied(4, 6, 16, alpha));
        }
        let clipped = ui.painter().with_clip_rect(canvas_rect.intersect(ui.clip_rect()));
        // 左半边 A
        clipped.image(
            tex_a.id(),
            left_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(self.split_ratio, 1.0)),
            Color32::WHITE,
        );
        // 右半边 B（按 cover 适配到同画幅以便严丝合缝对齐对比）
        clipped.image(
            tex_b.id(),
            right_rect,
            egui::Rect::from_min_max(egui::pos2(self.split_ratio, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        clipped.rect_stroke(stage, egui::CornerRadius::same(8), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(232, 226, 255, 58)), egui::StrokeKind::Inside);

        // 垂直发光分割刃 + 圆形拖拽手柄
        clipped.line_segment(
            [egui::pos2(split_x, stage.top()), egui::pos2(split_x, stage.bottom())],
            Stroke::new(4.0_f32, Color32::from_rgba_unmultiplied(156, 152, 255, 68)),
        );
        clipped.line_segment(
            [egui::pos2(split_x, stage.top()), egui::pos2(split_x, stage.bottom())],
            Stroke::new(1.6_f32, Color32::from_rgba_unmultiplied(244, 240, 255, 240)),
        );
        let knob = egui::pos2(split_x, stage.center().y);
        clipped.circle_filled(knob, 16.0, Color32::from_rgba_unmultiplied(26, 26, 62, 232));
        clipped.circle_stroke(knob, 16.0, Stroke::new(1.4_f32, theme::LAVENDER));
        clipped.text(knob, egui::Align2::CENTER_CENTER, "‹ ›", egui::FontId::proportional(13.0), Color32::WHITE);

        // A / B 玻璃角标与一键切换对比图 B
        let label_a = self.gallery_items.get(self.gallery_selected)
            .map(|e| format!("A · {}", e.item.model.as_deref().unwrap_or("主作品")))
            .unwrap_or_else(|| "A".to_owned());
        let label_b = self.gallery_items.get(idx_b)
            .map(|e| format!("B · {}", e.item.model.as_deref().unwrap_or("对比作品")))
            .unwrap_or_else(|| "B".to_owned());
        let chip_a = egui::Rect::from_min_size(stage.left_top() + egui::vec2(10.0, 10.0), Vec2::new(124.0, 24.0));
        clipped.rect_filled(chip_a, egui::CornerRadius::same(8), Color32::from_rgba_unmultiplied(18, 20, 48, 212));
        clipped.rect_stroke(chip_a, egui::CornerRadius::same(8), Stroke::new(1.0_f32, theme::ACCENT), egui::StrokeKind::Inside);
        clipped.text(chip_a.center(), egui::Align2::CENTER_CENTER, truncate_chars(&label_a, 14), egui::FontId::proportional(10.5), theme::INK);

        let chip_b = egui::Rect::from_min_size(egui::pos2(stage.right() - 134.0, stage.top() + 10.0), Vec2::new(124.0, 24.0));
        let resp_b = ui.interact(chip_b, ui.id().with("split_cycle_b"), egui::Sense::click());
        clipped.rect_filled(chip_b, egui::CornerRadius::same(8), Color32::from_rgba_unmultiplied(24, 20, 56, 212));
        clipped.rect_stroke(chip_b, egui::CornerRadius::same(8), Stroke::new(1.0_f32, theme::LAVENDER), egui::StrokeKind::Inside);
        clipped.text(chip_b.center(), egui::Align2::CENTER_CENTER, format!("{} ↻", truncate_chars(&label_b, 12)), egui::FontId::proportional(10.5), theme::INK);
        if resp_b.clicked() && self.gallery_items.len() >= 2 {
            let len = self.gallery_items.len();
            let mut next = (idx_b + 1) % len;
            if next == self.gallery_selected {
                next = (next + 1) % len;
            }
            self.split_secondary = Some(next);
            self.queue_gallery_preview(next);
        }
        if canvas_response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }

    /// 侧滑「词韵星盘」灵感抽屉：在生图页不离场，点选标签芯片实时拼入或移出提示词。
    fn draw_star_inspiration_drawer(&mut self, ui: &mut egui::Ui, canvas_rect: egui::Rect) {
        let drawer_w = (canvas_rect.width() * 0.42).clamp(250.0, 326.0);
        let drawer_rect = egui::Rect::from_min_max(
            egui::pos2(canvas_rect.right() - drawer_w - 8.0, canvas_rect.top() + 8.0),
            egui::pos2(canvas_rect.right() - 8.0, canvas_rect.bottom() - 8.0),
        );
        let painter = ui.painter();
        painter.rect_filled(drawer_rect, egui::CornerRadius::same(14), Color32::from_rgba_unmultiplied(18, 19, 44, 240));
        painter.rect_stroke(drawer_rect, egui::CornerRadius::same(14), Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(208, 202, 255, 88)), egui::StrokeKind::Inside);
        painter.line_segment(
            [egui::pos2(drawer_rect.left() + 14.0, drawer_rect.top() + 1.0), egui::pos2(drawer_rect.right() - 14.0, drawer_rect.top() + 1.0)],
            Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
        );

        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(drawer_rect.shrink(12.0))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        child.horizontal(|ui| {
            ui.label(RichText::new("词韵星盘").size(13.0).strong().color(theme::INK));
            let (sr, _) = ui.allocate_exact_size(Vec2::splat(13.0), egui::Sense::hover());
            theme::sparkle(ui.painter(), sr.center(), 4.5, theme::LAVENDER);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("收起").clicked() {
                    self.cloud_star_drawer = false;
                }
                if ui.small_button("完整工坊").clicked() {
                    self.cloud_star_drawer = false;
                    self.selected = Section::PromptWorkbench;
                }
            });
        });
        child.label(RichText::new("点选芯片直接拼入下方提示词，再点移出").size(10.5).color(FAINT));
        child.add_space(6.0);

        const GROUPS: [(&str, &[&str]); 5] = [
            ("光影", &["月光轮廓光", "体积丁达尔光", "伦勃朗柔光", "星尘散景光斑", "冷暖撞色霓虹"]),
            ("镜头", &["特写半身构图", "电影宽银幕", "微距浅景深", "低角度仰拍", "对称建筑透视"]),
            ("质地", &["琉璃半透明质感", "水彩宣纸晕染", "细腻厚涂插画", "丝绸珠光流泽", "磨砂黑金质感"]),
            ("气氛", &["静谧清冷月夜", "微风轻扬发丝", "漂浮光蝶与星屑", "空灵薄雾远景", "温柔梦境氛围"]),
            ("月光色卡", &["青墨月白主色", "长春花蓝与薰衣草紫", "银白四芒星点缀", "深邃星海夜空"]),
        ];

        egui::ScrollArea::vertical().id_salt("star_drawer_scroll").show(&mut child, |ui| {
            for (group, chips) in GROUPS {
                ui.label(RichText::new(group).size(11.0).strong().color(theme::ACCENT));
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                    for &chip in chips {
                        let active = self.image_prompt.contains(chip);
                        if theme::pill_button(ui, chip, active, Vec2::new(48.0, 24.0)).clicked() {
                            toggle_prompt_chip(&mut self.image_prompt, chip);
                        }
                    }
                });
                ui.add_space(8.0);
            }
        });
    }

    /// 画布正下方常驻「悬浮提示词琉璃浮岛」：随时输入、拖图、Ctrl+Enter 或一键直达生成。
    fn draw_cloud_prompt_dock(&mut self, ui: &mut egui::Ui) {
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let can_submit = if self.image_mode == ImageMode::Generate {
            !self.image_prompt.trim().is_empty() && (!self.compare_mode || self.compare_targets.len() >= 2)
        } else {
            !self.image_prompt.trim().is_empty() && !self.edit_files.is_empty()
        };
        let generating_now = self.jobs.values().any(|job| !is_terminal_job_state(&job.state));
        let submit_label = if self.image_mode == ImageMode::Edit {
            "编辑图片"
        } else if self.compare_mode {
            "发起对比"
        } else if !self.edit_files.is_empty() {
            "参考图生成"
        } else if generating_now {
            "继续生成"
        } else {
            "生成图片"
        };

        let mut trigger_submit = false;
        let inner = theme::floating_dock().show(ui, |ui| {
            let total_w = ui.available_width();
            let action_w = 118.0_f32;
            let input_w = (total_w - action_w - 14.0).max(180.0);
            ui.horizontal_top(|ui| {
                // 左侧输入与快捷芯片列
                ui.allocate_ui_with_layout(Vec2::new(input_w, 80.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let mode_tag = if self.image_mode == ImageMode::Edit { "编辑提示词" } else { "提示词" };
                        ui.label(RichText::new(mode_tag).size(11.5).strong().color(theme::INK));
                        let chars = self.image_prompt.chars().count();
                        ui.label(RichText::new(format!("{chars} 字")).size(10.5).color(FAINT));
                        if !self.edit_files.is_empty() {
                            ui.label(RichText::new(format!("· 参考图 {} 张", self.edit_files.len())).size(10.5).color(theme::ACCENT));
                        } else if self.image_mode == ImageMode::Edit {
                            ui.label(RichText::new("· 请先选择或拖入参考图").size(10.5).color(WARN));
                        }
                        if self.compare_mode && self.compare_targets.len() < 2 {
                            ui.label(RichText::new("· 对比需至少 2 个模型").size(10.5).color(WARN));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.image_prompt.is_empty() && ui.small_button("清空").clicked() {
                                self.image_prompt.clear();
                            }
                            if ui.small_button("+ 参考图").clicked() {
                                if let Some(paths) = rfd::FileDialog::new()
                                    .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                                    .pick_files()
                                {
                                    for path in paths {
                                        self.push_edit_file(path);
                                    }
                                }
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let focus_id = ui.id().with("cloud_prompt_edit");
                    let focused = ui.ctx().memory(|m| m.has_focus(focus_id));
                    if focused && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter)) && can_submit {
                        trigger_submit = true;
                    }
                    theme::glass_sunken()
                        .stroke(Stroke::new(1.0_f32, if focused { theme::ACCENT } else { theme::EDGE }))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.add_sized(
                                [ui.available_width(), 42.0],
                                egui::TextEdit::multiline(&mut self.image_prompt)
                                    .id(focus_id)
                                    .desired_rows(2)
                                    .hint_text("描述想生成或修改的画面，按 Ctrl+Enter 立刻起笔…")
                                    .background_color(Color32::TRANSPARENT)
                                    .text_color(TEXT)
                                    .frame(false),
                            );
                        });
                });
                ui.add_space(10.0);
                // 右侧流光主按钮与当前规格简报
                ui.allocate_ui_with_layout(Vec2::new(action_w, 80.0), egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add_space(4.0);
                    if theme::primary_button(ui, submit_label, can_submit, Vec2::new(action_w, 44.0)).clicked() {
                        trigger_submit = true;
                    }
                    ui.add_space(5.0);
                    let spec = if self.use_custom_size {
                        format!("{}x{}", self.custom_width, self.custom_height)
                    } else {
                        self.image_ratio.clone()
                    };
                    let brief = format!("{} · {}", truncate_chars(&model, 10), spec);
                    ui.label(RichText::new(brief).size(10.0).color(FAINT));
                });
            });
        });
        // 顶边一缕月白高光
        let r = inner.response.rect;
        ui.painter().line_segment(
            [egui::pos2(r.left() + 18.0, r.top() + 1.0), egui::pos2(r.right() - 18.0, r.top() + 1.0)],
            Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
        );
        if trigger_submit && can_submit {
            self.submit_cloud_image();
        }
    }

    /// 统一提交云端生成 / 多模型对比 / 参考图编辑。
    fn submit_cloud_image(&mut self) {
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = resolved_model_capabilities(&profile, &model);
        if self.image_mode == ImageMode::Generate {
            if self.compare_mode && self.compare_targets.len() >= 2 {
                self.launch_compare();
                return;
            }
            if !self.edit_files.is_empty() {
                let metadata = ImageEditMetadata {
                    profile_id: self.selected_profile_id.clone(),
                    model: nonempty(&model),
                    prompt: self.image_prompt.clone(),
                    size: Some(self.current_size(&profile, &model)),
                    quality: self.selected_quality(&profile, &model, &caps),
                    output_format: self.selected_output_format(&profile, &model, &caps),
                    extra_body: caps.extra_body,
                };
                self.queue(
                    Section::CloudImage,
                    "image_edit",
                    ApiCall::EditImage { metadata, files: self.edit_files.clone() },
                );
                return;
            }
            let size = self.current_size(&profile, &model);
            let request = ImageGenerationRequest {
                profile_id: self.selected_profile_id.clone(),
                model: model.clone(),
                prompt: self.image_prompt.clone(),
                size,
                quality: self.selected_quality(&profile, &model, &caps),
                output_format: if self.gif_mode {
                    Some("gif".to_owned())
                } else {
                    self.selected_output_format(&profile, &model, &caps)
                },
                frame_count: self.gif_mode.then_some(self.gif_frames),
                frame_duration_ms: self.gif_mode.then_some(self.gif_duration),
                extra_body: caps.extra_body,
                count: (self.image_count > 1).then_some(self.image_count),
            };
            self.queue(
                Section::CloudImage,
                "image_generate",
                ApiCall::GenerateImage(request),
            );
        } else if !self.edit_files.is_empty() {
            let metadata = ImageEditMetadata {
                profile_id: self.selected_profile_id.clone(),
                model: nonempty(&model),
                prompt: self.image_prompt.clone(),
                size: Some(self.current_size(&profile, &model)),
                quality: self.selected_quality(&profile, &model, &caps),
                output_format: self.selected_output_format(&profile, &model, &caps),
                extra_body: caps.extra_body,
            };
            self.queue(
                Section::CloudImage,
                "image_edit",
                ApiCall::EditImage {
                    metadata,
                    files: self.edit_files.clone(),
                },
            );
        }
    }

    fn draw_cloud_image_controls(&mut self, ui: &mut egui::Ui, narrow: bool) {
        theme::glass_card().show(ui, |ui| {
        // 右栏栏头：与左栏同高（28px 内容 + 分隔线），字 13/650
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(RichText::new("生成参数").size(13.0).strong().color(TEXT));
        });
        ui.separator();
        ui.add_space(4.0);
        // 模式切换：两等分按钮
        let full = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let btn = ((full - 6.0) * 0.5).max(60.0);
            for (mode, label) in [(ImageMode::Generate, "生成"), (ImageMode::Edit, "编辑")] {
                let active = self.image_mode == mode;
                if theme::pill_button(ui, label, active, Vec2::new(btn, 32.0)).clicked() {
                    self.image_mode = mode;
                }
            }
        });
        ui.add_space(6.0);
        // 渠道与模型：标签在上、控件满宽
        ui.label(RichText::new("渠道").size(11.0).color(FAINT));
        self.profile_selector(ui, "image_profile");
        ui.add_space(5.0);
        ui.label(RichText::new("模型").size(11.0).color(FAINT));
        self.draw_image_model_selector(ui);
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = resolved_model_capabilities(&profile, &model);
        if !caps.gif_support {
            self.gif_mode = false;
        }
        ui.add_space(6.0);
        self.draw_size_capabilities(ui, self.image_mode == ImageMode::Generate);
        // 数量：4 等分 "1 张".."4 张" 胶囊，GIF 模式下固定锁定 1
        if self.image_mode == ImageMode::Generate {
            if self.gif_mode {
                self.image_count = 1;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("数量").size(11.0).color(FAINT));
                if self.gif_mode {
                    ui.label(RichText::new("（GIF 模式锁定 1 组）").size(10.0).color(theme::WARN));
                }
            });
            ui.add_space(2.0);
            let q_full = ui.available_width();
            let q_btn = ((q_full - 18.0) * 0.25).max(46.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for value in 1u8..=4 {
                    let active = self.image_count == value;
                    let enabled = !self.gif_mode || value == 1;
                    let resp = ui.add_enabled_ui(enabled, |ui| {
                        theme::pill_button(ui, &format!("{value} 张"), active, Vec2::new(q_btn, 30.0))
                    }).inner;
                    if enabled && resp.clicked() {
                        self.image_count = value;
                    }
                }
            });
        }
        // 单模型 / 多模型对比
        if self.image_mode == ImageMode::Generate {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let full = ui.available_width();
                let btn = ((full - 6.0) * 0.5).max(60.0);
                for (mode, label) in [(false, "单模型"), (true, "多模型对比")] {
                    let active = self.compare_mode == mode;
                    if theme::pill_button(ui, label, active, Vec2::new(btn, 30.0)).clicked() && !active {
                        self.compare_mode = mode;
                    }
                }
            });
            if self.compare_mode {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("对比模型（至少两个）").size(11.0).color(FAINT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("已选 {} 个", self.compare_targets.len())).size(10.5).color(theme::ACCENT));
                    });
                });
                let candidates = self.compare_candidates();
                if candidates.is_empty() {
                    ui.label(RichText::new("还没有可用渠道 —— 先去「渠道设置」配一个。").size(11.0).color(WARN));
                } else {
                    egui::ScrollArea::vertical().id_salt("compare_models").max_height(132.0).show(ui, |ui| {
                        for (target_key, label_text) in &candidates {
                            let picked = self.compare_targets.iter().any(|(p, _)| p == target_key);
                            let short_label = truncate_chars(label_text, 28);
                            if theme::pill_button(ui, &short_label, picked, Vec2::new(ui.available_width(), 30.0)).clicked() {
                                if picked {
                                    self.compare_targets.retain(|(p, _)| p != target_key);
                                } else {
                                    self.compare_targets.push((target_key.clone(), String::new()));
                                }
                            }
                            ui.add_space(4.0);
                        }
                    });
                }
            }
        }
        ui.add_space(8.0);
        // 宽屏下提示词与主按钮已常驻在中央画布底部的「悬浮提示词浮岛」，右栏专注参数与参考图；
        // 窄屏下（与 draw_cloud_image 统一以可用宽 < 900.0 判定）就地提供快捷提示词输入与提交按钮，消除双框。
        if narrow {
            ui.horizontal(|ui| {
                ui.label(RichText::new("提示词").strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.image_prompt.is_empty() && ui.small_button("清空").clicked() {
                        self.image_prompt.clear();
                    }
                });
            });
            ui.add_space(4.0);
            theme::glass_sunken()
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.add_sized(
                        [ui.available_width(), 72.0],
                        egui::TextEdit::multiline(&mut self.image_prompt)
                            .desired_rows(3)
                            .hint_text("描述想生成或编辑的内容…")
                            .background_color(Color32::TRANSPARENT)
                            .text_color(TEXT)
                            .frame(false),
                    );
                });
            ui.add_space(6.0);
        }
        if self.image_mode == ImageMode::Generate {
            self.draw_reference_picker(ui);
            if !self.edit_files.is_empty() {
                ui.label(
                    RichText::new("带上参考图后会按「编辑」请求发送 —— 生成接口本身不接受参考图。")
                        .size(10.0)
                        .color(WARN),
                );
            }
            ui.add_space(6.0);
            if caps.gif_support {
                theme::glass_sunken()
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.checkbox(&mut self.gif_mode, "生成 GIF 动图");
                        if self.gif_mode {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("帧数").size(11.0).color(MUTED));
                                ui.add(egui::DragValue::new(&mut self.gif_frames).range(2..=16));
                                ui.add_space(8.0);
                                ui.label(RichText::new("毫秒/帧").size(11.0).color(MUTED));
                                ui.add(egui::Slider::new(&mut self.gif_duration, 20..=2000).step_by(10.0));
                            });
                        }
                    });
                ui.add_space(6.0);
            }
            if narrow {
                let can_submit = !self.image_prompt.trim().is_empty()
                    && (!self.compare_mode || self.compare_targets.len() >= 2);
                if theme::primary_button(ui, "生成图片", can_submit, Vec2::new(ui.available_width(), 38.0)).clicked() {
                    self.submit_cloud_image();
                }
                ui.add_space(6.0);
            }
            egui::CollapsingHeader::new(RichText::new("生成说明").size(11.0).color(MUTED))
                .id_salt("generate_help")
                .show(ui, |ui| {
                    for line in [
                        "· 出图时间取决于渠道：云端一般 10–60 秒，本地丹房首次要加载模型，可能 1–3 分钟。",
                        "· 任务排队不等于已完成。界面顶部显示「Core 已就绪」只代表服务在跑，作品要等下载完成才会出现在这里。",
                        "· 尺寸按「比例 + 档位」组合。不同模型支持的比例不同，选到不支持的组合会被 Core 拒绝并回一条明确错误。",
                        "· 一次最多 4 张。多张会并发下载，其中一张失败不影响其它张——成功的那些仍会列出来。",
                        "· 生成结果会自动收录进「作品图库」；如果配了工作区，还会另存一份到你指定的目录。",
                    ] {
                        ui.label(RichText::new(line).size(10.5).color(FAINT));
                    }
                });
            self.draw_result(ui, "image_generate");
        } else {
            self.draw_reference_picker(ui);
            ui.add_space(6.0);
            if self.edit_files.is_empty() {
                ui.label(RichText::new("至少选择或拖入 1 张参考图后才可编辑。").size(10.5).color(WARN));
                ui.add_space(4.0);
            }
            if narrow {
                let can_edit = !self.image_prompt.trim().is_empty() && !self.edit_files.is_empty();
                if theme::primary_button(ui, "编辑图片", can_edit, Vec2::new(ui.available_width(), 38.0)).clicked() {
                    self.submit_cloud_image();
                }
                ui.add_space(4.0);
            }
            ui.label(RichText::new("参考图会以多部分表单上传；请求结果不会显示本地路径。").small().color(MUTED));
            self.draw_result(ui, "image_edit");
        }
        if !self.save_status.is_empty() {
            ui.add_space(6.0);
            let tone = if self.save_status.contains("失败") || self.save_status.contains("无法") {
                ERR
            } else {
                OK
            };
            ui.label(RichText::new(&self.save_status).size(11.0).color(tone));
        }
        });
    }

    fn draw_image_model_selector(&mut self, ui: &mut egui::Ui) {
        let profile = self.active_profile();
        let mut options: Vec<String> = profile.models.keys().cloned().collect();
        let default_model = profile.model.trim();
        if !default_model.is_empty() && !options.iter().any(|m| m == default_model) {
            options.insert(0, default_model.to_owned());
        }
        if options.is_empty() {
            // ★ 和 gallery_query 同一个坑：TextEdit 自带的底是白的，
            //   只设 background_color 会被外层填充盖回去。
            //   做法是外面套一层深色玻璃 Frame，输入框自己透明、无框。
            theme::glass_sunken()
                .inner_margin(egui::Margin::symmetric(10, 3))
                .show(ui, |ui| {
                    ui.add_sized(
                        [190.0, 26.0],
                        egui::TextEdit::singleline(&mut self.image_model)
                            .hint_text("模型名称")
                            .background_color(Color32::TRANSPARENT)
                            .text_color(TEXT)
                            .frame(false),
                    );
                });
        } else {
            egui::ComboBox::from_id_salt("image_model")
                .selected_text(if self.image_model.is_empty() {
                    profile.model.clone()
                } else {
                    self.image_model.clone()
                })
                .show_ui(ui, |ui| {
                    for model in options {
                        if ui
                            .selectable_label(self.image_model == model, model.clone())
                            .clicked()
                        {
                            self.image_model = model;
                            self.reset_cloud_image_selections();
                        }
                    }
                });
        }
    }

    fn current_size(&self, profile: &Profile, model: &str) -> String {
        if self.use_custom_size {
            return format!("{}x{}", self.custom_width, self.custom_height);
        }
        if !self.image_size.is_empty() {
            return self.image_size.clone();
        }
        let caps = resolved_model_capabilities(profile, model);
        effective_size_table(profile, model, &caps)
            .values()
            .find_map(|tiers| tiers.values().next().cloned())
            .or_else(|| caps.sizes.first().cloned())
            .unwrap_or_default()
    }

    fn selected_quality(&self, profile: &Profile, model: &str, caps: &api::ModelCapabilities) -> Option<String> {
        nonempty(&self.image_quality).or_else(|| {
            caps.qualities
                .iter()
                .find(|quality| quality.eq_ignore_ascii_case("auto"))
                .cloned()
                .or_else(|| caps.qualities.first().cloned())
                .or_else(|| provider_default_quality(profile, model))
        })
    }

    fn selected_output_format(&self, profile: &Profile, model: &str, caps: &api::ModelCapabilities) -> Option<String> {
        nonempty(&self.image_format).or_else(|| {
            caps.output_formats
                .iter()
                .find(|format| format.eq_ignore_ascii_case("png"))
                .cloned()
                .or_else(|| caps.output_formats.first().cloned())
                .or_else(|| provider_default_format(profile, model))
        })
    }

    /// 参考图选择区（支持点击选择 + 系统文件拖放，最多 5 张，带 64px 缩略图与角标移除）。
    fn draw_reference_picker(&mut self, ui: &mut egui::Ui) {
        const MAX_REFS: usize = 5;
        let dropping = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        for path in dropped {
            self.push_edit_file(path);
        }

        ui.label(RichText::new(format!("参考图（{}/{MAX_REFS}）", self.edit_files.len())).size(11.0).color(FAINT));
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 82.0), egui::Sense::click());
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(10),
            if dropping { Color32::from_rgba_unmultiplied(142, 166, 255, 36) } else { theme::GLASS_LO },
        );
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(10),
            Stroke::new(
                if dropping { 1.5_f32 } else { 1.0_f32 },
                if dropping { theme::ACCENT } else { theme::EDGE },
            ),
            egui::StrokeKind::Inside,
        );
        let center = rect.center();
        painter.text(
            center - Vec2::new(0.0, 12.0),
            egui::Align2::CENTER_CENTER,
            "+",
            egui::FontId::proportional(20.0),
            if dropping { theme::INK } else { theme::LAVENDER },
        );
        painter.text(
            center + Vec2::new(0.0, 8.0),
            egui::Align2::CENTER_CENTER,
            if dropping { "松开即可添加参考图" } else { "点击选择或直接拖入图片" },
            egui::FontId::proportional(11.5),
            if dropping { theme::INK } else { MUTED },
        );
        painter.text(
            center + Vec2::new(0.0, 26.0),
            egui::Align2::CENTER_CENTER,
            "支持 PNG / JPG / WebP，最多 5 张",
            egui::FontId::proportional(10.0),
            FAINT,
        );
        if resp.clicked() && self.edit_files.len() < MAX_REFS {
            if let Some(files) = rfd::FileDialog::new()
                .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                .pick_files()
            {
                for file in files {
                    self.push_edit_file(file);
                }
            }
        }
        if !self.edit_files.is_empty() {
            ui.add_space(6.0);
            let paths = self.edit_files.clone();
            for path in &paths {
                if !self.ref_thumbnails.contains_key(path) {
                    let loaded = load_ref_thumbnail(ui.ctx(), path);
                    self.ref_thumbnails.insert(path.clone(), loaded);
                }
            }
            let mut remove: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for (index, path) in paths.iter().enumerate() {
                    let side = 62.0;
                    let (t_rect, t_resp) = ui.allocate_exact_size(Vec2::splat(side), egui::Sense::click());
                    let painter = ui.painter();
                    painter.rect_filled(t_rect, egui::CornerRadius::same(8), theme::GLASS_LO);
                    if let Some(Some(tex)) = self.ref_thumbnails.get(path) {
                        let size = tex.size_vec2();
                        let short = size.x.min(size.y).max(1.0);
                        let uv = egui::Rect::from_min_max(
                            egui::pos2((size.x - short) * 0.5 / size.x, (size.y - short) * 0.5 / size.y),
                            egui::pos2((size.x + short) * 0.5 / size.x, (size.y + short) * 0.5 / size.y),
                        );
                        theme::paint_rounded_image(painter, tex.id(), t_rect, uv, 8, theme::GLASS_LO);
                    } else {
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("图");
                        painter.text(t_rect.center(), egui::Align2::CENTER_CENTER, truncate_chars(name, 6), egui::FontId::proportional(10.0), FAINT);
                    }
                    painter.rect_stroke(t_rect, egui::CornerRadius::same(8), Stroke::new(1.0_f32, theme::EDGE), egui::StrokeKind::Inside);
                    // 右上角 × 删除按钮
                    let badge_c = egui::pos2(t_rect.right() - 9.0, t_rect.top() + 9.0);
                    let badge_r = egui::Rect::from_center_size(badge_c, Vec2::splat(16.0));
                    let x_resp = ui.interact(badge_r, ui.id().with(("ref_rm", index)), egui::Sense::click());
                    painter.circle_filled(badge_c, 8.0, Color32::from_rgba_unmultiplied(18, 16, 48, if x_resp.hovered() { 245 } else { 205 }));
                    painter.text(badge_c, egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(11.0), theme::INK);
                    if x_resp.clicked() {
                        remove = Some(index);
                    } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        t_resp.on_hover_text(format!("{name}（点击 × 移除）"));
                    }
                }
            });
            if let Some(index) = remove {
                self.edit_files.remove(index);
            }
            if let Some(first_path) = self.edit_files.first().cloned() {
                ui.add_space(4.0);
                if ui
                    .small_button("局部涂抹重绘蒙版")
                    .on_hover_text("在第一张参考图上用画笔涂抹需要 AI 修改的局部区域")
                    .clicked()
                {
                    match std::fs::read(&first_path) {
                        Ok(bytes) => match image::load_from_memory(&bytes) {
                            Ok(img) => {
                                let rgba = img.to_rgba8();
                                let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                                let color = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
                                let tex = ui.ctx().load_texture(
                                    format!("inpaint_src_{}", first_path.display()),
                                    color,
                                    egui::TextureOptions::LINEAR,
                                );
                                let title = first_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("参考图局部重绘")
                                    .to_owned();
                                self.inpaint_source_tex = Some(tex);
                                self.inpaint_mask.open_for_image(title, Some(first_path), w, h);
                            }
                            Err(err) => {
                                let msg = format!("局部涂抹底图解码失败：{err}");
                                self.save_status = msg.clone();
                                self.results.insert(
                                    "image_edit".to_owned(),
                                    ResultView { tone: ERR, status: msg, body: None },
                                );
                            }
                        },
                        Err(err) => {
                            let msg = format!("局部涂抹底图读取失败：{err}");
                            self.save_status = msg.clone();
                            self.results.insert(
                                "image_edit".to_owned(),
                                ResultView { tone: ERR, status: msg, body: None },
                            );
                        }
                    }
                }
            }
        }
    }

    fn draw_size_capabilities(&mut self, ui: &mut egui::Ui, include_gif: bool) {
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = resolved_model_capabilities(&profile, &model);
        let table = effective_size_table(&profile, &model, &caps);
        let ratios = sorted_ratios(&table);
        if let Some(first_ratio) = ratios.first() {
            if !table.contains_key(&self.image_ratio) {
                self.image_ratio = first_ratio.clone();
            }
            let tiers = table.get(&self.image_ratio).expect("ratio selected from table");
            if !tiers.contains_key(&self.image_tier) {
                self.image_tier = ["2K", "1K"]
                    .into_iter()
                    .find(|tier| tiers.contains_key(*tier))
                    .map(str::to_owned)
                    .unwrap_or_else(|| tiers.keys().next().cloned().unwrap_or_default());
            }
        }
        if !caps.supports_custom_size {
            self.use_custom_size = false;
        }
        let selected_quality = self.selected_quality(&profile, &model, &caps);
        let selected_format = self.selected_output_format(&profile, &model, &caps);
        if !ratios.is_empty() {
            ui.label(RichText::new("构图比例").size(11.0).color(FAINT));
            ui.add_space(4.0);
            let mut chosen_ratio = None;
            let avail_w = ui.available_width();
            let gap = 5.0_f32;
            let cols = ratios.len().clamp(3, 5);
            let chip_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).clamp(44.0, 68.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(gap, gap);
                for ratio in &ratios {
                    let active = !self.use_custom_size && self.image_ratio == *ratio;
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(chip_w, 40.0), egui::Sense::click());
                    let hov = resp.hovered();
                    let fill = if active {
                        Color32::from_rgba_unmultiplied(134, 126, 240, 108)
                    } else if hov {
                        theme::GLASS_HI
                    } else {
                        theme::GLASS_LO
                    };
                    let stroke = if active {
                        Stroke::new(1.2_f32, theme::ACCENT)
                    } else {
                        Stroke::new(1.0_f32, theme::EDGE)
                    };
                    ui.painter().rect_filled(r, egui::CornerRadius::same(9), fill);
                    ui.painter().rect_stroke(r, egui::CornerRadius::same(9), stroke, egui::StrokeKind::Inside);
                    // 绘制按真实比例缩放的微型画框示意图标
                    let (rw, rh) = parse_ratio_dims(ratio);
                    let max_box = 15.0_f32;
                    let (bw, bh) = if rw >= rh {
                        (max_box, (max_box * rh / rw).max(6.0))
                    } else {
                        ((max_box * rw / rh).max(6.0), max_box)
                    };
                    let box_rect = egui::Rect::from_center_size(
                        egui::pos2(r.center().x, r.top() + 13.0),
                        Vec2::new(bw, bh),
                    );
                    ui.painter().rect_stroke(
                        box_rect,
                        egui::CornerRadius::same(2),
                        Stroke::new(1.2_f32, if active { Color32::WHITE } else { theme::LAVENDER }),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        egui::pos2(r.center().x, r.bottom() - 9.0),
                        egui::Align2::CENTER_CENTER,
                        ratio,
                        egui::FontId::proportional(9.5),
                        if active { theme::INK } else { theme::DIM },
                    );
                    if hov {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        chosen_ratio = Some(ratio.clone());
                    }
                }
            });
            if let Some(ratio) = chosen_ratio {
                self.use_custom_size = false;
                self.image_ratio = ratio;
                self.image_tier.clear();
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("清晰度").size(11.0).color(FAINT));
                let tiers = table.get(&self.image_ratio).cloned().unwrap_or_default();
                if !tiers.contains_key(&self.image_tier) {
                    self.image_tier = tiers.keys().next().cloned().unwrap_or_default();
                }
                let tier_label = |tier: &str, table: &std::collections::BTreeMap<String, String>| -> String {
                    match table.get(tier) {
                        Some(pixels) => format!("{tier} · {pixels}"),
                        None => tier.to_owned(),
                    }
                };
                let mut chosen_tier = None;
                egui::ComboBox::from_id_salt("image_tier")
                    .width((ui.available_width() - 8.0).max(120.0))
                    .selected_text(if self.use_custom_size {
                        "已启用自定义尺寸".to_owned()
                    } else if self.image_tier.is_empty() {
                        "无规格".to_owned()
                    } else {
                        tier_label(&self.image_tier, &tiers)
                    })
                    .show_ui(ui, |ui| {
                        for (tier, pixels) in tiers.iter() {
                            let label = format!("{tier} · {pixels}");
                            if ui.selectable_label(!self.use_custom_size && self.image_tier == *tier, label).clicked() {
                                chosen_tier = Some(tier.clone());
                            }
                        }
                    });
                if let Some(tier) = chosen_tier {
                    self.use_custom_size = false;
                    self.image_tier = tier;
                }
            });
            if !self.use_custom_size {
                if let Some(size) = table.get(&self.image_ratio).and_then(|tiers| tiers.get(&self.image_tier)) {
                    self.image_size = size.clone();
                }
                ui.label(RichText::new(format!("请求尺寸 {}（上游可能微调）", self.image_size)).size(10.5).monospace().color(ACCENT));
            }
        } else if !caps.sizes.is_empty() {
            ui.label(RichText::new("尺寸").size(11.0).color(FAINT));
            egui::ComboBox::from_id_salt("image_size")
                .selected_text(if self.use_custom_size { "自定义".to_owned() } else if self.image_size.is_empty() { caps.sizes[0].clone() } else { self.image_size.clone() })
                .show_ui(ui, |ui| {
                    for size in &caps.sizes {
                        if ui.selectable_label(!self.use_custom_size && self.image_size == *size, size).clicked() {
                            self.use_custom_size = false;
                            self.image_size = size.clone();
                        }
                    }
                });
        }
        // 自定义尺寸独立于 size_table / sizes 分支，保证 size_table 非空且支持自定义尺寸（含 GIF 512x512）时始终可用
        if caps.supports_custom_size {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.use_custom_size, "自定义尺寸");
                if include_gif && self.gif_mode {
                    if ui
                        .small_button("512×512 (GIF)")
                        .on_hover_text("一键启用自定义尺寸并填入 GIF 常用分辨率 512×512")
                        .clicked()
                    {
                        self.use_custom_size = true;
                        self.custom_width = 512;
                        self.custom_height = 512;
                    }
                }
            });
            if self.use_custom_size {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.custom_width).range(64..=16384).prefix("W "));
                    ui.label(RichText::new("×").size(11.0).color(FAINT));
                    ui.add(egui::DragValue::new(&mut self.custom_height).range(64..=16384).prefix("H "));
                    ui.label(
                        RichText::new(format!("{}x{}", self.custom_width, self.custom_height))
                            .size(10.5)
                            .monospace()
                            .color(ACCENT),
                    );
                });
            }
        }
        ui.add_space(6.0);
        // 质量与格式从尺寸分支独立出来，保证有 sizeTable 的模型同样可选质量与输出格式
        let half = (ui.available_width() - 9.0) * 0.5;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.allocate_ui_with_layout(Vec2::new(half, 52.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("质量").size(11.0).color(FAINT));
                ui.add_space(3.0);
                if caps.qualities.is_empty() {
                    let hint = selected_quality.clone().map(|v| format!("渠道默认 · {v}")).unwrap_or_else(|| "渠道默认".to_owned());
                    ui.add_sized([half - 8.0, 26.0], egui::TextEdit::singleline(&mut self.image_quality).background_color(theme::GLASS_LO).text_color(TEXT).hint_text(hint));
                } else {
                    egui::ComboBox::from_id_salt("image_quality")
                        .width(half - 8.0)
                        .selected_text(selected_quality.clone().unwrap_or_else(|| "渠道默认".to_owned()))
                        .show_ui(ui, |ui| {
                            for quality in &caps.qualities {
                                if ui.selectable_label(self.image_quality == *quality, quality).clicked() {
                                    self.image_quality = quality.clone();
                                }
                            }
                        });
                }
            });
            ui.allocate_ui_with_layout(Vec2::new(half, 52.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("格式").size(11.0).color(FAINT));
                ui.add_space(3.0);
                if self.gif_mode && include_gif {
                    ui.label(RichText::new("GIF 动图").size(11.5).color(theme::LAVENDER));
                } else if caps.output_formats.is_empty() {
                    let hint = selected_format.clone().map(|v| format!("渠道默认 · {v}")).unwrap_or_else(|| "渠道默认".to_owned());
                    ui.add_sized([half - 8.0, 26.0], egui::TextEdit::singleline(&mut self.image_format).background_color(theme::GLASS_LO).text_color(TEXT).hint_text(hint));
                } else {
                    egui::ComboBox::from_id_salt("image_format")
                        .width(half - 8.0)
                        .selected_text(selected_format.clone().unwrap_or_else(|| "渠道默认".to_owned()))
                        .show_ui(ui, |ui| {
                            for format in &caps.output_formats {
                                if ui.selectable_label(self.image_format == *format, format).clicked() {
                                    self.image_format = format.clone();
                                }
                            }
                        });
                }
            });
        });
        if include_gif && !caps.gif_support {
            ui.label(RichText::new("当前模型不支持 GIF").size(11.0).color(WARN));
        }
        if self.image_mode == ImageMode::Edit && !caps.edit_support {
            ui.label(RichText::new("当前模型未声明支持编辑").size(11.0).color(WARN));
        }
        if self.use_custom_size {
            ui.label(RichText::new("自定义尺寸会按原值发送，并由 Core 根据模型能力校验。").small().color(MUTED));
        }
    }

    /// 灵感素材：541 条内置提示词。
    ///
    /// 参考实现把它放在顶部独立页签。这里放在提示词工坊里 ——
    /// 它们是同一件事的两个来源（自己的词库 / 公开案例），分开两页反而要来回跳。
    fn draw_inspiration(&mut self, ui: &mut egui::Ui) {
        theme::glass_card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("灵感素材").strong().color(ACCENT));
                ui.label(
                    RichText::new(format!("{} 条公开案例", self.inspiration_cases.len()))
                        .size(10.5)
                        .color(FAINT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("加载").clicked() {
                        self.queue(Section::PromptWorkbench, "inspiration_catalog", ApiCall::Inspiration);
                    }
                });
            });
            if !self.inspiration_loaded {
                ui.label(
                    RichText::new("点「加载」拉取内置提示词库（541 条，含分类与风格标签）。")
                        .size(11.0)
                        .color(FAINT),
                );
                return;
            }
            ui.add_space(6.0);
            // 搜索 + 分类
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 20.0).max(180.0);
                let resp = theme::glass_sunken()
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.add_sized(
                            Vec2::new(width, 24.0),
                            egui::TextEdit::singleline(&mut self.inspiration_query)
                                .hint_text("搜标题或提示词")
                                .background_color(Color32::TRANSPARENT)
                                .text_color(TEXT)
                                .frame(false),
                        )
                    })
                    .inner;
                if resp.changed() {
                    self.inspiration_search_due = Some(Instant::now() + Duration::from_millis(220));
                } else if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.inspiration_search_due = None;
                    let q = self.inspiration_query.clone();
                    self.queue(
                        Section::PromptWorkbench,
                        "inspiration_search",
                        ApiCall::InspirationSearch { q, category: self.inspiration_category.clone() },
                    );
                }
            });
            if !self.inspiration_categories.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let mut pick: Option<Option<String>> = None;
                    let all = self.inspiration_category.is_none();
                    if ui.selectable_label(all, RichText::new("全部").size(11.0)).clicked() && !all {
                        pick = Some(None);
                    }
                    for cat in self.inspiration_categories.clone() {
                        let active = self.inspiration_category.as_deref() == Some(cat.as_str());
                        if ui.selectable_label(active, RichText::new(&cat).size(11.0)).clicked() && !active {
                            pick = Some(Some(cat));
                        }
                    }
                    if let Some(next) = pick {
                        self.inspiration_search_due = None;
                        self.inspiration_category = next.clone();
                        let q = self.inspiration_query.clone();
                        self.queue(
                            Section::PromptWorkbench,
                            "inspiration_search",
                            ApiCall::InspirationSearch { q, category: next },
                        );
                    }
                });
            }
            ui.add_space(6.0);
            // 案例列表：标题 + 分类 + 「用这条」和「复制」
            let cases: Vec<_> = self.inspiration_cases.iter().take(40).cloned().collect();
            let mut use_prompt: Option<String> = None;
            let mut copy_prompt: Option<String> = None;
            egui::ScrollArea::vertical().id_salt("inspiration_list").max_height(260.0).show(ui, |ui| {
                for case in &cases {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&case.title).size(12.0).color(TEXT));
                        if !case.category.is_empty() {
                            ui.label(RichText::new(&case.category).size(10.0).color(FAINT));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("复制").clicked() {
                                copy_prompt = Some(case.prompt.clone());
                            }
                            if ui.small_button("用这条").clicked() {
                                use_prompt = Some(case.prompt.clone());
                            }
                        });
                    });
                }
            });
            if let Some(prompt) = copy_prompt {
                if !prompt.trim().is_empty() {
                    ui.ctx().copy_text(prompt);
                }
            }
            if let Some(prompt) = use_prompt {
                // 直接带回生成页，省掉「复制 → 切页 → 粘贴」三步。
                self.image_prompt = prompt;
                self.selected = Section::CloudImage;
            }
        });
    }

    fn draw_prompt_workbench(&mut self, ui: &mut egui::Ui) {
        self.draw_inspiration(ui);
        ui.add_space(10.0);
        theme::glass_card().show(ui, |ui| {
        ui.label(RichText::new("词库管理").strong().color(ACCENT));
        ui.horizontal_wrapped(|ui| {
            if ui.button("选择提示词目录").clicked() {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.prompt_folder = Some(folder);
                }
            }
            ui.label(
                RichText::new(
                    self.prompt_folder
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("未选择目录"),
                )
                .color(MUTED),
            );
            if ui.button("刷新提示词库").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_catalog",
                    ApiCall::PromptCatalog,
                );
            }
            if ui.button("导入").clicked() {
                if let Some(folder) = &self.prompt_folder {
                    self.queue(
                        Section::PromptWorkbench,
                        "prompt_import",
                        ApiCall::PromptImport {
                            folder: folder.clone(),
                        },
                    );
                } else {
                    let msg = "请先点击「选择提示词目录」选定文件夹后再执行导入。".to_owned();
                    self.save_status = msg.clone();
                    self.results.insert(
                        "prompt_import".to_owned(),
                        ResultView { tone: WARN, status: msg, body: None },
                    );
                }
            }
            ui.checkbox(&mut self.prompt_show_nsfw, "显示 NSFW 匹配项");
        });
        self.draw_result(ui, "prompt_catalog");
        self.draw_result(ui, "prompt_import");
        ui.add_space(10.0);
        ui.label(RichText::new("提示词草稿").strong());
        // ★ 必须包一层 glass_sunken + 透明背景。
        //   直接 add 一个 TextEdit 时，它会用默认的极端背景色铺底，
        //   深色主题里那一块会亮得刺眼 —— 截图里就是一块白补丁。
        theme::glass_sunken().show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.prompt_text)
                    .desired_rows(8)
                    .hint_text("输入标签或提示词草稿")
                    .background_color(Color32::TRANSPARENT)
                    .text_color(TEXT)
                    .frame(false),
            );
        });
        ui.horizontal(|ui| {
            if ui.button("解析标签").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_parse",
                    ApiCall::PromptParse(PromptParseRequest {
                        text: self.prompt_text.clone(),
                        show_nsfw: self.prompt_show_nsfw,
                    }),
                );
            }
            ui.separator();
            for (idx, name) in ["MOSS", "WAI", "Pony", "Animagine", "Krea"]
                .iter()
                .enumerate()
            {
                ui.checkbox(&mut self.compile_formats[idx], *name);
            }
            ui.checkbox(&mut self.include_negative, "包含负面提示词");
            if ui.button("编译").clicked() {
                let formats = ["moss", "wai", "pony", "animagine", "krea"]
                    .iter()
                    .zip(self.compile_formats.iter())
                    .filter_map(|(name, enabled)| enabled.then_some((*name).to_owned()))
                    .collect();
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_compile",
                    ApiCall::PromptCompile(PromptCompileRequest {
                        draft: self.prompt_text.clone(),
                        formats,
                        include_negative: self.include_negative,
                    }),
                );
            }
        });
        ui.horizontal(|ui| {
            self.profile_selector(ui, "expand_profile");
            let profile = self.active_profile();
            ui.label(
                RichText::new(format!(
                    "文本模型：{}",
                    profile
                        .text_model
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or("渠道默认")
                ))
                .color(MUTED),
            );
            ui.checkbox(&mut self.expand_nsfw, "扩展 NSFW 内容");
            if ui.button("使用文本模型扩写").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_expand",
                    ApiCall::PromptExpand(PromptExpandRequest {
                        profile_id: self.selected_profile_id.clone(),
                        text_model: profile.text_model.as_deref().and_then(nonempty),
                        prompt: self.prompt_text.clone(),
                        nsfw: self.expand_nsfw,
                    }),
                );
            }
        });
        ui.label(RichText::new("扩写使用 Core 选择的文本模型；使用模板回退时会由 Core 返回说明。").small().color(MUTED));
        self.draw_result(ui, "prompt_parse");
        self.draw_result(ui, "prompt_compile");
        self.draw_result(ui, "prompt_expand");
        });
    }

    /// 丹房参数面板。
    ///
    /// 后端（`DanfangOverrides`）支持 18 个字段，但界面不给入口就等于没有 ——
    /// 那正是这一轮要补的另一半。控件按「标签在上、控件在下」排，与云端生图页同构。
    fn draw_danfang_params(&mut self, ui: &mut egui::Ui) {
        let half = (ui.available_width() - 9.0) * 0.5;
        // 模式
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("模式").size(11.0).color(FAINT));
                egui::ComboBox::from_id_salt("danfang_mode")
                    .width(half - 8.0)
                    .selected_text(if self.comfy_params.mode == "img2img" { "图生图" } else { "文生图" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.comfy_params.mode, "txt2img".to_owned(), "文生图");
                        ui.selectable_value(&mut self.comfy_params.mode, "img2img".to_owned(), "图生图");
                    });
            });
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("批量").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.batch).range(1..=8));
            });
        });
        // 尺寸：宽 × 高，附 32 倍数提示
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("宽").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.width).range(64..=4096).speed(32));
            });
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("高").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.height).range(64..=4096).speed(32));
            });
        });
        // SDXL 对 32 倍数敏感，界面上直接提示，别等 Core 吸附后再猜
        let aligned = self.comfy_params.width % 32 == 0 && self.comfy_params.height % 32 == 0;
        ui.label(
            RichText::new(if aligned { "尺寸是 32 的倍数" } else { "不是 32 的倍数，Core 会自动吸附并在结果里说明" })
                .size(10.5)
                .color(if aligned { FAINT } else { WARN }),
        );
        // 采样参数
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("步数").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.steps).range(1..=150));
            });
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("CFG").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.cfg).range(0.0..=30.0).speed(0.05));
            });
        });
        // 模型 / 采样器 / 调度器：有清单就给下拉，没有就退回手填
        for (label, salt, value, options) in [
            ("模型", "danfang_ckpt", &mut self.comfy_params.ckpt, &self.comfy_params.ckpt_options),
            ("采样器", "danfang_sampler", &mut self.comfy_params.sampler, &self.comfy_params.sampler_options),
            ("调度器", "danfang_scheduler", &mut self.comfy_params.scheduler, &self.comfy_params.scheduler_options),
        ] {
            ui.label(RichText::new(label).size(11.0).color(FAINT));
            if options.is_empty() {
                ui.add_sized([ui.available_width(), 22.0], egui::TextEdit::singleline(value).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("填 ComfyUI 里的名称，或先点「刷新模型清单」"));
            } else {
                egui::ComboBox::from_id_salt(salt)
                    .width(ui.available_width() - 8.0)
                    .selected_text(if value.is_empty() { "（默认）".to_owned() } else { value.clone() })
                    .show_ui(ui, |ui| {
                        for option in options.iter() {
                            if ui.selectable_label(value.as_str() == option.as_str(), option).clicked() {
                                *value = option.clone();
                            }
                        }
                    });
            }
        }
        // 种子：-1 表示随机，Core 会回传实际用的那个值
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 9.0;
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("种子（-1 随机）").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::DragValue::new(&mut self.comfy_params.seed).range(-1..=i64::MAX));
            });
            ui.allocate_ui_with_layout(Vec2::new(half, 50.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.label(RichText::new("文件名前缀").size(11.0).color(FAINT));
                ui.add_sized([half - 8.0, 22.0], egui::TextEdit::singleline(&mut self.comfy_params.prefix).background_color(theme::GLASS_LO).text_color(TEXT));
            });
        });
        // ★ 图生图：底图 + 重绘幅度。
        //   后端 DanfangParams 早就有 initImage 与 denoise 两个字段，`graph()` 也会用它们，
        //   但界面上一直没有入口 —— 用户选了「图生图」却没法指定底图，等于这个模式用不了。
        if self.comfy_params.mode == "img2img" {
            ui.label(RichText::new("底图（ComfyUI input 目录里的文件名）").size(11.0).color(FAINT));
            ui.add_sized(
                [ui.available_width(), 22.0],
                egui::TextEdit::singleline(&mut self.comfy_params.init_image).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("例如 ref.png，先把图放进 ComfyUI 的 input 目录"),
            );
            ui.label(RichText::new("重绘幅度").size(11.0).color(FAINT));
            ui.add(egui::Slider::new(&mut self.comfy_params.denoise, 0.0..=1.0).step_by(0.05));
        }
        // ★ IPAdapter：开关 + 参考图 + 权重。
        //   原来只有 ipa_on / ipa_weight 两个字段能存值，界面上一行都没有。
        ui.add_space(4.0);
        ui.checkbox(&mut self.comfy_params.ipa_on, RichText::new("启用 IPAdapter 参考图").size(11.5));
        if self.comfy_params.ipa_on {
            ui.label(RichText::new("参考图（ComfyUI input 目录里的文件名）").size(11.0).color(FAINT));
            ui.add_sized(
                [ui.available_width(), 22.0],
                egui::TextEdit::singleline(&mut self.comfy_params.ipa_ref).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("例如 style.png"),
            );
            ui.label(RichText::new("参考权重").size(11.0).color(FAINT));
            ui.add(egui::Slider::new(&mut self.comfy_params.ipa_weight, 0.0..=2.0).step_by(0.05));
        }
        ui.add_space(4.0);
        // 负面提示词
        ui.label(RichText::new("负面提示词").size(11.0).color(FAINT));
        ui.add(egui::TextEdit::multiline(&mut self.comfy_params.negative).background_color(theme::GLASS_LO).text_color(TEXT).desired_rows(2).hint_text("不想出现的东西"));
        if !self.comfy_adjustments.is_empty() {
            for note in self.comfy_adjustments.clone() {
                ui.label(RichText::new(note).size(10.5).color(WARN));
            }
        }
    }

    /// 只把跟默认值不同的字段发出去。
    /// 全发等于让「界面的默认值」覆盖掉「Core 配置里的默认值」，那会悄悄改掉用户的设定。
    fn danfang_overrides(&self) -> Option<api::DanfangOverridesRequest> {
        let form = &self.comfy_params;
        let defaults = DanfangForm::default();
        let mut overrides = api::DanfangOverridesRequest::default();
        let mut any = false;
        if form.mode != defaults.mode { overrides.mode = Some(form.mode.clone()); any = true; }
        if !form.negative.trim().is_empty() { overrides.negative = Some(form.negative.clone()); any = true; }
        if !form.ckpt.trim().is_empty() { overrides.ckpt = Some(form.ckpt.clone()); any = true; }
        if form.width != defaults.width { overrides.width = Some(form.width); any = true; }
        if form.height != defaults.height { overrides.height = Some(form.height); any = true; }
        if form.steps != defaults.steps { overrides.steps = Some(form.steps); any = true; }
        if (form.cfg - defaults.cfg).abs() > f32::EPSILON { overrides.cfg = Some(form.cfg); any = true; }
        if !form.sampler.trim().is_empty() && form.sampler != defaults.sampler { overrides.sampler = Some(form.sampler.clone()); any = true; }
        if !form.scheduler.trim().is_empty() && form.scheduler != defaults.scheduler { overrides.scheduler = Some(form.scheduler.clone()); any = true; }
        if form.seed != defaults.seed { overrides.seed = Some(form.seed); any = true; }
        if form.batch != defaults.batch { overrides.batch = Some(form.batch); any = true; }
        if form.ipa_on != defaults.ipa_on { overrides.ipa_on = Some(form.ipa_on); any = true; }
        if (form.ipa_weight - defaults.ipa_weight).abs() > f32::EPSILON { overrides.ipa_weight = Some(form.ipa_weight); any = true; }
        if (form.denoise - defaults.denoise).abs() > f32::EPSILON { overrides.denoise = Some(form.denoise); any = true; }
        if !form.init_image.trim().is_empty() { overrides.init_image = Some(form.init_image.clone()); any = true; }
        if !form.ipa_ref.trim().is_empty() { overrides.ipa_ref = Some(form.ipa_ref.clone()); any = true; }
        if form.prefix != defaults.prefix { overrides.prefix = Some(form.prefix.clone()); any = true; }
        any.then_some(overrides)
    }

    fn draw_comfy(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            theme::glass_card_show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("引擎").strong().color(ACCENT));
                    if ui.button("刷新状态").clicked() { self.queue(Section::ComfyUi, "comfy_status", ApiCall::ComfyStatus); }
                    for (label, action) in [("启动", ComfyAction::Start), ("静息", ComfyAction::Idle), ("停止", ComfyAction::Stop)] { if ui.button(label).clicked() { self.queue(Section::ComfyUi, "comfy_action", ApiCall::ComfyAction { action }); } }
                    if ui.button("模型与能力状态").clicked() { self.queue(Section::Profiles, "capabilities", ApiCall::Capabilities); }
                });
                self.draw_result(ui, "comfy_status"); self.draw_result(ui, "comfy_action"); self.draw_result(ui, "capabilities");
            });
            ui.add_space(8.0);
            let wide = ui.available_width() >= 850.0;
            if wide {
                let _panel_style = ui.style().clone();
                ui.columns(3, |c| {
                theme::glass_card_show(&mut c[0], |ui| {
                    rail_header(ui, "任务与历史", None);
                    ui.label(RichText::new("提交任务后在中栏查看结果；用任务 ID 查历史或导入作品库。").size(11.5).color(FAINT));
                    ui.add_space(6.0);
                    ui.add(egui::TextEdit::singleline(&mut self.comfy_prompt_id).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("ComfyUI prompt ID"));
                    if ui.add_enabled(!self.comfy_prompt_id.is_empty() && !self.comfy_history_in_flight, egui::Button::new("查询任务历史")).clicked() { self.comfy_history_polls_left = 1; self.comfy_history_next_poll = Some(Instant::now()); }
                    if ui.add_enabled(valid_comfy_prompt_id(&self.comfy_prompt_id) && !self.comfy_import_in_flight, egui::Button::new("导入到作品库")).clicked() { self.comfy_import_in_flight = true; self.comfy_import_job_id = None; self.queue(Section::ComfyUi, "comfy_import", ApiCall::ComfyImport { prompt_id: self.comfy_prompt_id.clone() }); }
                    if ui.button("返回首页看作品").clicked() { self.selected = Section::Home; if !self.gallery_loading { self.gallery_loading = true; self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 }); } }
                    if self.comfy_import_in_flight { ui.label(RichText::new(if self.comfy_import_job_id.is_some() { "导入任务处理中…" } else { "正在提交导入…" }).color(WARN)); }
                    if self.comfy_history_in_flight { ui.label(RichText::new("正在查询").color(WARN)); }
                    self.draw_result(ui, "comfy_history"); self.draw_result(ui, "comfy_import");
                });
                theme::glass_card_show(&mut c[1], |ui| {
                    rail_header(ui, "画布", Some("滚轮缩放 · 拖空白平移 · 拖节点移动"));
                    // 工具栏
                    ui.horizontal(|ui| {
                        if ui.small_button("适应内容").clicked() {
                            let content = canvas_content_rect(&self.canvas_doc);
                            let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(800.0, 520.0));
                            self.canvas_view.fit(screen, content);
                        }
                        ui.label(RichText::new(format!("{} 个节点 · {}%", self.canvas_doc.items.len(), (self.canvas_view.zoom * 100.0).round() as i32)).size(10.5).color(FAINT));
                        if !self.comfy_prompt.trim().is_empty() || !self.gallery_items.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("把最近作品放上画布").clicked() {
                                    self.place_recent_on_canvas();
                                }
                            });
                        }
                    });
                    // 「模型眼中的画布」——Core 的 digest 是纯文本，刻意不带坐标。
                    // 显示它不是给用户看的（用户看得见画布），是让用户能判断
                    // 「模型到底知不知道我摆了什么」。
                    if !self.canvas_digest.is_empty() {
                        ui.label(
                            RichText::new(format!("模型看到：{}", self.canvas_digest))
                                .size(10.0)
                                .color(Color32::from_rgba_unmultiplied(130, 150, 175, 200)),
                        );
                    }
                    ui.add_space(4.0);
                    let available = ui.available_size();
                    let (rect, _) = ui.allocate_exact_size(available, egui::Sense::hover());
                    // 画布用自己的纹理缓存；图库里也有的，退回去借一份（避免重复下载）。
                    let mut lookup = self.canvas_textures.clone();
                    for entry in self.gallery_items.iter() {
                        if let Some(texture) = entry.texture.as_ref() {
                            lookup.entry(entry.item.asset_id.clone()).or_insert_with(|| texture.clone());
                        }
                    }
                    let resolve = move |id: &str| lookup.get(id).cloned();
                    let outcome = crate::canvas::draw_canvas(ui, &mut self.canvas_doc, &mut self.canvas_view, rect, &resolve);
                    // 只在「结构变了」时推：拖动或选中。缩放平移不算 —— 模型不需要知道你看多远。
                    if outcome.moved.is_some() || outcome.selection_changed {
                        self.mark_canvas_dirty();
                    }
                });
                theme::glass_card_show(&mut c[1], |ui| {
                    self.draw_result(ui, "comfy_generate");
                });
                theme::glass_card_show(&mut c[2], |ui| {
                    rail_header(ui, "工作流与提示词", None);
                    ui.add_space(4.0);
                    ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::CoreSelected, "Core 当前选定（默认）");
                    ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::BuiltinDanfang, "内置丹房");
                    ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::Custom, "配置指定工作流");
                    if self.comfy_workflow_choice == ComfyWorkflowChoice::Custom { ui.add(egui::TextEdit::singleline(&mut self.comfy_custom_workflow).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("Core 已配置的工作流 ID")); }
                    ui.label(RichText::new("提示词").color(TEXT));
                    ui.add(egui::TextEdit::multiline(&mut self.comfy_prompt).background_color(theme::GLASS_LO).text_color(TEXT).desired_rows(4).hint_text("输入 ComfyUI 工作流提示词"));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("生成参数").strong().color(TEXT));
                        if ui.small_button("刷新模型清单").clicked() {
                            self.queue(Section::ComfyUi, "comfy_options", ApiCall::ComfyOptions);
                        }
                    });
                    self.draw_danfang_params(ui);
                    ui.add_space(6.0);
                    let workflow = match self.comfy_workflow_choice { ComfyWorkflowChoice::CoreSelected => None, ComfyWorkflowChoice::BuiltinDanfang => Some("danfang".to_owned()), ComfyWorkflowChoice::Custom => Some(self.comfy_custom_workflow.trim().to_owned()) };
                    let ready = self.comfy_workflow_choice != ComfyWorkflowChoice::Custom || !self.comfy_custom_workflow.trim().is_empty();
                    let overrides = self.danfang_overrides();
                    if ui.add_enabled(!self.comfy_prompt.trim().is_empty() && ready, egui::Button::new("提交本地生成任务")).clicked() {
                        self.comfy_adjustments.clear();
                        self.queue(Section::ComfyUi, "comfy_generate", ApiCall::ComfyGenerate(api::ComfyGenerateRequest { prompt: self.comfy_prompt.clone(), workflow, params: overrides.clone() }));
                    }
                    if !self.comfy_params.ckpt_options.is_empty() || !self.comfy_params.sampler_options.is_empty() {
                        ui.label(RichText::new(format!("已加载 {} 个模型 / {} 个采样器", self.comfy_params.ckpt_options.len(), self.comfy_params.sampler_options.len())).size(10.5).color(FAINT));
                    }
                    if self.comfy_prompt.trim().is_empty() { ui.label(RichText::new("请输入提示词后再提交。").small().color(WARN)); }
                });
                });
            } else { ui.vertical(|ui| {
                ui.label(RichText::new("工作流与提示词").strong().color(ACCENT));
                ui.horizontal_wrapped(|ui| { ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::CoreSelected, "Core 当前选定（默认）"); ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::BuiltinDanfang, "内置丹房"); ui.selectable_value(&mut self.comfy_workflow_choice, ComfyWorkflowChoice::Custom, "配置指定工作流"); });
                if self.comfy_workflow_choice == ComfyWorkflowChoice::Custom { ui.add(egui::TextEdit::singleline(&mut self.comfy_custom_workflow).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("Core 已配置的工作流 ID")); }
                ui.add(egui::TextEdit::multiline(&mut self.comfy_prompt).background_color(theme::GLASS_LO).text_color(TEXT).desired_rows(4).hint_text("输入 ComfyUI 工作流提示词"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("生成参数").strong().color(TEXT));
                    if ui.small_button("刷新模型清单").clicked() {
                        self.queue(Section::ComfyUi, "comfy_options", ApiCall::ComfyOptions);
                    }
                });
                self.draw_danfang_params(ui);
                let workflow = match self.comfy_workflow_choice { ComfyWorkflowChoice::CoreSelected => None, ComfyWorkflowChoice::BuiltinDanfang => Some("danfang".to_owned()), ComfyWorkflowChoice::Custom => Some(self.comfy_custom_workflow.trim().to_owned()) };
                let ready = self.comfy_workflow_choice != ComfyWorkflowChoice::Custom || !self.comfy_custom_workflow.trim().is_empty();
                let overrides = self.danfang_overrides();
                if ui.add_enabled(!self.comfy_prompt.trim().is_empty() && ready, egui::Button::new("提交本地生成任务")).clicked() {
                    self.comfy_adjustments.clear();
                    self.queue(Section::ComfyUi, "comfy_generate", ApiCall::ComfyGenerate(api::ComfyGenerateRequest { prompt: self.comfy_prompt.clone(), workflow, params: overrides.clone() }));
                }
                if self.comfy_prompt.trim().is_empty() { ui.label(RichText::new("请输入提示词后再提交。").small().color(WARN)); }
                ui.separator(); ui.label(RichText::new("任务结果 / 缩略图预览").strong().color(ACCENT));
                theme::glass_sunken().show(ui, |ui| { ui.set_min_height(100.0); ui.vertical_centered(|ui| { ui.add_space(20.0); ui.label("生成结果预览"); ui.add_space(20.0); }); }); self.draw_result(ui, "comfy_generate");
                ui.horizontal_wrapped(|ui| { ui.add_sized([200.0, 26.0], egui::TextEdit::singleline(&mut self.comfy_prompt_id).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("ComfyUI prompt ID")); if ui.add_enabled(!self.comfy_prompt_id.is_empty() && !self.comfy_history_in_flight, egui::Button::new("查询任务历史")).clicked() { self.comfy_history_polls_left = 1; self.comfy_history_next_poll = Some(Instant::now()); } if ui.add_enabled(valid_comfy_prompt_id(&self.comfy_prompt_id) && !self.comfy_import_in_flight, egui::Button::new("导入到作品库")).clicked() { self.comfy_import_in_flight = true; self.comfy_import_job_id = None; self.queue(Section::ComfyUi, "comfy_import", ApiCall::ComfyImport { prompt_id: self.comfy_prompt_id.clone() }); } if ui.button("返回首页看作品").clicked() { self.selected = Section::Home; if !self.gallery_loading { self.gallery_loading = true; self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 }); } } }); self.draw_result(ui, "comfy_history"); self.draw_result(ui, "comfy_import");
                if self.comfy_import_in_flight { ui.label(RichText::new(if self.comfy_import_job_id.is_some() { "导入任务处理中…" } else { "正在提交导入…" }).color(WARN)); } if self.comfy_history_in_flight { ui.label(RichText::new("正在查询").color(WARN)); }
            }); }
        });
    }

    /// 独立「可画式设计画板 / 分镜故事板」工作区。
    fn draw_design_board_page(&mut self, ui: &mut egui::Ui) {
        let thumb_count = self.gallery_items.len().min(12);
        for idx in 0..thumb_count {
            self.queue_gallery_thumbnail(idx);
        }
        let gallery_thumbs: Vec<crate::design_board::DesignGalleryThumb<'_>> = self
            .gallery_items
            .iter()
            .map(|entry| crate::design_board::DesignGalleryThumb {
                job_id: &entry.item.job_id,
                asset_id: &entry.item.asset_id,
                label: entry
                    .item
                    .model
                    .as_deref()
                    .unwrap_or_else(|| media_type_label(&entry.item.media_type)),
                texture: entry.texture.as_ref(),
            })
            .collect();
        let actions = crate::design_board::draw_design_board(
            ui,
            &mut self.design_board,
            &mut self.canvas_doc,
            &mut self.canvas_view,
            &gallery_thumbs,
            &self.canvas_textures,
            &self.canvas_digest,
        );
        for action in actions {
            match action {
                crate::design_board::DesignBoardAction::CanvasEdited => {
                    self.mark_canvas_dirty();
                }
                crate::design_board::DesignBoardAction::RequestCanvasTextures { keys } => {
                    for (job_id, asset_id) in keys {
                        self.queue_canvas_texture_pair(&job_id, &asset_id);
                    }
                }
                crate::design_board::DesignBoardAction::PushCanvasToCore => {
                    self.canvas_push_due = None;
                    self.canvas_sequence += 1;
                    let payload = self
                        .canvas_doc
                        .push_payload("native-desktop", self.canvas_sequence);
                    self.queue(
                        Section::Canvas,
                        "canvas_push",
                        ApiCall::CanvasPush {
                            session: "default".to_owned(),
                            payload,
                        },
                    );
                    self.queue(
                        Section::Canvas,
                        "canvas_digest",
                        ApiCall::CanvasDigest {
                            session: "default".to_owned(),
                        },
                    );
                    self.design_board.status_note = "已将设计板状态同步给 Core 与 Agent".to_owned();
                }
                crate::design_board::DesignBoardAction::PullCanvasFromCore => {
                    self.canvas_force_pull = true;
                    self.queue(
                        Section::Canvas,
                        "canvas_get_state",
                        ApiCall::CanvasGetState {
                            session: "default".to_owned(),
                        },
                    );
                    self.design_board.status_note = "正在拉取 Agent 写入的最新设计板…".to_owned();
                }
                crate::design_board::DesignBoardAction::ExportPng {
                    frame_id,
                    destination,
                } => {
                    let home_dir = std::env::var("CREATIVE_STUDIO_HOME")
                        .ok()
                        .map(PathBuf::from);
                    let res = self.canvas_doc.export_frame_png(
                        frame_id.as_deref(),
                        |job_id, asset_id| {
                            if let Some(asset) = self
                                .generated_assets
                                .iter()
                                .find(|a| a.job_id == job_id && a.asset_id == asset_id)
                            {
                                if let Ok(img) = image::open(&asset.temp_path) {
                                    return Some(img.to_rgba8());
                                }
                            }
                            if let Some(root) = &home_dir {
                                for ext in ["png", "jpg", "webp"] {
                                    let p = root
                                        .join("assets")
                                        .join(job_id)
                                        .join(format!("{asset_id}.{ext}"));
                                    if let Ok(img) = image::open(&p) {
                                        return Some(img.to_rgba8());
                                    }
                                }
                            }
                            None
                        },
                        &destination,
                    );
                    match res {
                        Ok((w, h)) => {
                            self.design_board.status_note =
                                format!("已导出高清 PNG（{w}×{h}）至 {}", destination.display());
                        }
                        Err(err) => {
                            self.design_board.status_note = format!("导出 PNG 失败：{err}");
                        }
                    }
                }
                crate::design_board::DesignBoardAction::SendStoryboardToVideo { items } => {
                    if items.is_empty() {
                        self.design_board.status_note =
                            "画布里还没有带图库作品的分镜图像，请先从左侧「图库」拖入图片。".to_owned();
                    } else if self.selected_project_id.is_empty() {
                        self.queue(
                            Section::Video,
                            "video_create",
                            ApiCall::VideoCreateExt {
                                name: "设计板分镜影片".to_owned(),
                                width: 1280,
                                height: 720,
                                fps: 30,
                            },
                        );
                        self.video_status_banner = format!(
                            "已创建分镜视频工程，请进入后一键把 {} 张分镜图添加到时间线",
                            items.len()
                        );
                        self.go_to(Section::Video);
                    } else {
                        let pid = self.selected_project_id.clone();
                        for (_label, job_id, asset_id) in &items {
                            self.queue(
                                Section::Video,
                                "video_attach_gallery",
                                ApiCall::VideoAttachGallery {
                                    project_id: pid.clone(),
                                    job_id: job_id.clone(),
                                    asset_id: asset_id.clone(),
                                    duration_ms: 3500,
                                    ken_burns: "zoom-in".to_owned(),
                                },
                            );
                        }
                        self.video_status_banner =
                            format!("已将设计板 {} 个分镜送入视频时间线", items.len());
                        self.go_to(Section::Video);
                    }
                }
                crate::design_board::DesignBoardAction::PlaceGalleryImage {
                    job_id,
                    asset_id,
                    label,
                } => {
                    let stage_rect = self
                        .design_board
                        .last_stage_rect
                        .or_else(|| Some(ui.available_rect_before_wrap()));
                    let center = crate::design_board::viewport_center_world(
                        &self.canvas_view,
                        stage_rect,
                    );
                    let mut node = crate::canvas::CanvasNode::image(
                        uuid::Uuid::new_v4().to_string(),
                        job_id.clone(),
                        asset_id.clone(),
                        center - Vec2::new(150.0, 120.0),
                        Vec2::new(300.0, 240.0),
                    )
                    .with_label(label);
                    node.opacity = 1.0;
                    let added_id = self.canvas_doc.add_node(node);
                    if let Some(tex) = self
                        .gallery_items
                        .iter()
                        .find(|e| e.item.job_id == job_id && e.item.asset_id == asset_id)
                        .and_then(|e| e.texture.clone())
                    {
                        self.canvas_textures
                            .insert(format!("{job_id}:{asset_id}"), tex.clone());
                        self.canvas_textures
                            .insert(asset_id.clone(), tex.clone());
                        if let Some(item) = self.canvas_doc.items.iter_mut().find(|it| it.id == added_id) {
                            item.texture = Some(tex);
                        }
                    } else {
                        self.queue_canvas_texture_pair(&job_id, &asset_id);
                    }
                    self.mark_canvas_dirty();
                }
                crate::design_board::DesignBoardAction::ExportToGallery {
                    title,
                    width,
                    height,
                } => {
                    let sources = self.collect_design_board_image_sources();
                    match crate::design_board::render_board_to_png(&self.canvas_doc, width, height, &sources) {
                        Ok(png_bytes) => {
                            self.design_board_send_to_video = false;
                            self.design_board.status_note =
                                format!("正在将设计画板（{width}×{height}）收录进作品图库…");
                            self.queue(
                                Section::Canvas,
                                "gallery_import_png",
                                ApiCall::GalleryImportPng { title, png_bytes },
                            );
                        }
                        Err(err) => {
                            self.design_board.status_note = format!("渲染画板失败：{err}");
                        }
                    }
                }
                crate::design_board::DesignBoardAction::SendToVideo {
                    title,
                    width,
                    height,
                } => {
                    let sources = self.collect_design_board_image_sources();
                    match crate::design_board::render_board_to_png(&self.canvas_doc, width, height, &sources) {
                        Ok(png_bytes) => {
                            self.design_board_send_to_video = true;
                            self.design_board.status_note =
                                format!("正在渲染画板（{width}×{height}）并送入视频工坊…");
                            self.queue(
                                Section::Canvas,
                                "gallery_import_png",
                                ApiCall::GalleryImportPng { title, png_bytes },
                            );
                        }
                        Err(err) => {
                            self.design_board.status_note = format!("渲染画板失败：{err}");
                        }
                    }
                }
            }
        }
    }

    fn collect_design_board_image_sources(&self) -> HashMap<String, image::RgbaImage> {
        let mut sources = HashMap::new();
        let home_dir = std::env::var("CREATIVE_STUDIO_HOME").ok().map(PathBuf::from);
        for node in self.canvas_doc.nodes() {
            if let crate::canvas::DesignElement::Image { job_id, asset_id } = node.element {
                let key = format!("{job_id}:{asset_id}");
                if sources.contains_key(&key) {
                    continue;
                }
                if let Some(asset) = self
                    .generated_assets
                    .iter()
                    .find(|a| a.job_id == job_id && a.asset_id == asset_id)
                {
                    if let Ok(img) = image::open(&asset.temp_path) {
                        sources.insert(key, img.to_rgba8());
                        continue;
                    }
                }
                if let Some(root) = &home_dir {
                    for ext in ["png", "jpg", "webp"] {
                        let p = root
                            .join("assets")
                            .join(&job_id)
                            .join(format!("{asset_id}.{ext}"));
                        if let Ok(img) = image::open(&p) {
                            sources.insert(key, img.to_rgba8());
                            break;
                        }
                    }
                }
            }
        }
        sources
    }

    /// 四合一「月下视频工坊」：多轨剪辑台 / AI 视频生成 / HTML 代码动画 / 导出中心。
    fn draw_video(&mut self, ui: &mut egui::Ui) {
        self.sync_active_video_preview();
        // Wave 3：每帧同步实时立体声 VU 电平表、MIDI 节拍标尺、V2 PIP 贴图与 A1 音轨有声监听
        let meter = self.audio_engine.meter();
        self.video_studio.audio_vu_levels = if self.video_studio.audio_muted {
            (0.0, 0.0)
        } else {
            (
                meter.left_rms.max(meter.left_peak * 0.72).clamp(0.0, 1.0),
                meter.right_rms.max(meter.right_peak * 0.72).clamp(0.0, 1.0),
            )
        };
        self.video_studio.beat_markers_ms = self
            .midi_beat_markers_by_video
            .get(&self.selected_project_id)
            .cloned()
            .unwrap_or_default();
        if let Some(active_proj) = self
            .video_project_views
            .iter()
            .find(|p| p.id == self.selected_project_id)
            .or_else(|| self.video_project_views.first())
            .cloned()
        {
            if let Some(first_audio) = active_proj.audio_clips.first() {
                let mid = first_audio.media_id.clone();
                let clip_key = format!("video_audio:{mid}");
                if self.video_audio_loaded_media_id.as_deref() != Some(mid.as_str())
                    && self.video_audio_loading_media_id.as_deref() != Some(mid.as_str())
                    && !mid.is_empty()
                {
                    self.video_audio_loading_media_id = Some(mid.clone());
                    self.queue(
                        Section::Video,
                        "video_audio_wav",
                        ApiCall::VideoFetchAudioWav { media_id: mid.clone() },
                    );
                }
                let want_play = self.video_studio.playing
                    && !self.video_studio.audio_muted
                    && !first_audio.is_muted();
                if want_play && !self.video_audio_was_playing && self.audio_engine.has_clip(&clip_key) {
                    let offset_ms = self.video_studio.playhead_ms.saturating_sub(first_audio.start_ms);
                    self.audio_engine.play_clip(
                        &clip_key,
                        offset_ms,
                        first_audio.volume.clamp(0.0, 1.5),
                        None,
                    );
                    self.video_audio_was_playing = true;
                } else if !want_play && self.video_audio_was_playing {
                    self.audio_engine.stop_clip();
                    self.video_audio_was_playing = false;
                }
            } else if self.video_audio_was_playing {
                self.audio_engine.stop_clip();
                self.video_audio_was_playing = false;
            }
            for pip in &active_proj.pip_clips {
                if !self.video_studio.pip_textures.contains_key(&pip.media_id) {
                    if let Some(tex) = self.video_pip_textures.get(&pip.media_id).cloned().or_else(|| {
                        self.gallery_items
                            .iter()
                            .find(|e| e.item.asset_id == pip.media_id || e.item.job_id == pip.media_id)
                            .and_then(|e| e.preview.clone().or_else(|| e.texture.clone()))
                    }) {
                        self.video_studio.pip_textures.insert(pip.media_id.clone(), tex);
                    }
                }
            }
        }
        let gallery_items: Vec<crate::video_studio::VideoGalleryItem<'_>> = self
            .gallery_items
            .iter()
            .map(|entry| crate::video_studio::VideoGalleryItem {
                job_id: &entry.item.job_id,
                asset_id: &entry.item.asset_id,
                label: entry
                    .item
                    .model
                    .as_deref()
                    .unwrap_or_else(|| media_type_label(&entry.item.media_type)),
                media_type: &entry.item.media_type,
                texture: entry.texture.as_ref(),
            })
            .collect();
        let model_lists: Vec<Vec<String>> = self
            .profiles
            .iter()
            .map(|p| {
                let mut m: Vec<String> = p.models.keys().cloned().collect();
                if !p.model.is_empty() && !m.contains(&p.model) {
                    m.insert(0, p.model.clone());
                }
                m
            })
            .collect();
        let profile_choices: Vec<crate::video_studio::VideoProfileChoice<'_>> = self
            .profiles
            .iter()
            .zip(model_lists.iter())
            .map(|(p, ms)| crate::video_studio::VideoProfileChoice {
                id: &p.id,
                label: if p.label.is_empty() { &p.id } else { &p.label },
                provider: &p.provider,
                default_model: &p.model,
                models: ms.as_slice(),
            })
            .collect();
        let job_status_of = |jid: &Option<String>| -> (Option<String>, Option<u8>) {
            let Some(id) = jid.as_deref() else {
                return (None, None);
            };
            if let Some(job) = self.jobs.get(id) {
                let pct = if is_terminal_job_state(&job.state) {
                    Some(100)
                } else {
                    Some(45)
                };
                (Some(format!("{} · {}", job_state_label(&job.state), &id[..id.len().min(8)])), pct)
            } else {
                (None, None)
            }
        };
        let (export_status, export_progress) = job_status_of(&self.video_export_job_id);
        let (ai_job_status, ai_job_progress) = job_status_of(&self.video_ai_job_id);
        let (html_job_status, html_job_progress) = job_status_of(&self.video_html_job_id);
        let ctx = crate::video_studio::VideoStudioContext {
            projects: &self.video_project_views,
            selected_project_id: (!self.selected_project_id.is_empty())
                .then_some(self.selected_project_id.as_str()),
            gallery: &gallery_items,
            profiles: &profile_choices,
            html_templates: &self.html_templates,
            monitor_texture: self.video_monitor_tex.as_ref(),
            preview_engine: Some(&self.video_preview),
            hw_display_name: self.video_hw_label.as_deref(),
            hw_accelerated: self.video_hw_accelerated,
            director_presets: &self.director_presets,
            ffmpeg_available: self.video_ffmpeg_available,
            export_enabled: self.video_export_enabled,
            export_status: export_status.as_deref(),
            export_progress,
            ai_job_status: ai_job_status.as_deref(),
            ai_job_progress,
            html_job_status: html_job_status.as_deref(),
            html_job_progress,
            status_banner: (!self.video_status_banner.is_empty())
                .then_some(self.video_status_banner.as_str()),
        };
        let actions = crate::video_studio::draw_video_studio(ui, &mut self.video_studio, &ctx);
        for action in actions {
            match action {
                crate::video_studio::VideoStudioAction::RefreshProjects => {
                    self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                    self.queue(Section::Video, "video_hardware", ApiCall::VideoHardware);
                    self.queue(Section::Video, "video_presets", ApiCall::VideoPresets);
                    self.video_preview.force_refresh();
                }
                crate::video_studio::VideoStudioAction::CreateProject {
                    name,
                    width,
                    height,
                    fps,
                } => {
                    self.queue(
                        Section::Video,
                        "video_create",
                        ApiCall::VideoCreateExt { name, width, height, fps },
                    );
                }
                crate::video_studio::VideoStudioAction::SelectProject { id } => {
                    self.selected_project_id = id;
                    self.sync_active_video_preview();
                }
                crate::video_studio::VideoStudioAction::DeleteProject { id } => {
                    self.queue(
                        Section::Video,
                        "video_delete_project",
                        ApiCall::VideoDeleteProject { project_id: id },
                    );
                }
                crate::video_studio::VideoStudioAction::UploadLocalVideo { project_id, file } => {
                    self.selected_project_id = project_id;
                    self.queue(Section::Video, "video_upload", ApiCall::VideoUpload { file });
                }
                crate::video_studio::VideoStudioAction::UploadLocalAudio { project_id, file } => {
                    self.video_pending_audio_project = Some(project_id);
                    self.queue(
                        Section::Video,
                        "video_audio_upload",
                        ApiCall::VideoUploadAudio { file },
                    );
                }
                crate::video_studio::VideoStudioAction::ImportGalleryToProject {
                    project_id,
                    job_id,
                    asset_id,
                    duration_ms,
                    ken_burns,
                } => {
                    self.queue(
                        Section::Video,
                        "video_attach_gallery",
                        ApiCall::VideoAttachGallery {
                            project_id,
                            job_id,
                            asset_id,
                            duration_ms,
                            ken_burns,
                        },
                    );
                }
                crate::video_studio::VideoStudioAction::ApplyEdit {
                    project_id,
                    edit_json,
                } => {
                    self.queue(
                        Section::Video,
                        "video_edit",
                        ApiCall::VideoEditJson {
                            project_id,
                            edit: edit_json,
                        },
                    );
                }
                crate::video_studio::VideoStudioAction::UndoProject { project_id } => {
                    self.queue(
                        Section::Video,
                        "video_undo",
                        ApiCall::VideoUndo { project_id },
                    );
                }
                crate::video_studio::VideoStudioAction::RedoProject { project_id } => {
                    self.queue(
                        Section::Video,
                        "video_redo",
                        ApiCall::VideoRedo { project_id },
                    );
                }
                crate::video_studio::VideoStudioAction::RequestFramePreview {
                    project_id,
                    at_ms,
                }
                | crate::video_studio::VideoStudioAction::RequestScrubFrame {
                    project_id,
                    at_ms,
                } => {
                    // 统一走独立后台预览引擎（Latest-Wins），绝不堵塞单线程控制面 API 队列
                    self.video_preview
                        .request_scrub_frame(&self.api_origin, &project_id, at_ms);
                }
                crate::video_studio::VideoStudioAction::ExportProject { project_id, format } => {
                    self.queue(
                        Section::Video,
                        "video_export",
                        ApiCall::VideoExport { project_id, format },
                    );
                }
                crate::video_studio::VideoStudioAction::GenerateAiVideo { payload } => {
                    self.queue(
                        Section::Video,
                        "video_generate",
                        ApiCall::VideoGenerate { payload },
                    );
                }
                crate::video_studio::VideoStudioAction::LoadHtmlTemplates => {
                    self.queue(
                        Section::Video,
                        "html_anim_templates",
                        ApiCall::HtmlAnimTemplates,
                    );
                }
                crate::video_studio::VideoStudioAction::RenderHtmlAnimation { payload } => {
                    self.queue(
                        Section::Video,
                        "html_anim_render",
                        ApiCall::HtmlAnimRender { payload },
                    );
                }
                crate::video_studio::VideoStudioAction::EnableVideoExport => {
                    self.queue(
                        Section::Video,
                        "video_config",
                        ApiCall::VideoSetConfig { allow_export: true },
                    );
                }
                crate::video_studio::VideoStudioAction::ToggleAudioMute { muted } => {
                    self.video_studio.audio_muted = muted;
                    if muted {
                        self.audio_engine.stop_clip();
                        self.video_audio_was_playing = false;
                    }
                }
                crate::video_studio::VideoStudioAction::AttachGalleryPip {
                    project_id,
                    job_id,
                    asset_id,
                    name,
                    start_ms,
                    duration_ms,
                } => {
                    if let Some(tex) = self
                        .gallery_items
                        .iter()
                        .find(|e| e.item.job_id == job_id && e.item.asset_id == asset_id)
                        .and_then(|e| e.preview.clone().or_else(|| e.texture.clone()))
                    {
                        self.video_pip_textures.insert(asset_id.clone(), tex.clone());
                        self.video_studio.pip_textures.insert(asset_id.clone(), tex);
                    }
                    let payload = serde_json::json!({
                        "jobId": job_id,
                        "assetId": asset_id,
                        "startMs": start_ms,
                        "endMs": start_ms.saturating_add(duration_ms.max(500)),
                        "x": 0.68,
                        "y": 0.08,
                        "scale": 0.28,
                        "opacity": 1.0,
                        "label": name,
                    });
                    self.queue(
                        Section::Video,
                        "video_attach_pip",
                        ApiCall::VideoAttachPip { project_id, payload },
                    );
                }
                crate::video_studio::VideoStudioAction::UpdatePip { project_id, pip } => {
                    if let Ok(pip_val) = serde_json::to_value(&pip) {
                        self.queue(
                            Section::Video,
                            "video_edit",
                            ApiCall::VideoEditJson {
                                project_id,
                                edit: serde_json::json!({
                                    "operation": "update_pip",
                                    "pip": pip_val,
                                }),
                            },
                        );
                    }
                }
                crate::video_studio::VideoStudioAction::RemovePip { project_id, pip_id } => {
                    self.queue(
                        Section::Video,
                        "video_edit",
                        ApiCall::VideoEditJson {
                            project_id,
                            edit: serde_json::json!({
                                "operation": "remove_pip",
                                "pipId": pip_id,
                            }),
                        },
                    );
                }
                crate::video_studio::VideoStudioAction::ImportSrt {
                    project_id,
                    srt,
                    replace,
                } => {
                    self.queue(
                        Section::Video,
                        "video_edit",
                        ApiCall::VideoEditJson {
                            project_id,
                            edit: serde_json::json!({
                                "operation": "import_srt",
                                "srt": srt,
                                "replace": replace,
                            }),
                        },
                    );
                    self.video_studio.tts_status = "正在解析并写入 SRT 字幕轨…".to_owned();
                }
                crate::video_studio::VideoStudioAction::ExportSrt {
                    project_id,
                    target_path,
                } => {
                    self.video_srt_export_target = Some(target_path);
                    self.queue(
                        Section::Video,
                        "video_export_srt",
                        ApiCall::VideoExportSrt { project_id },
                    );
                }
                crate::video_studio::VideoStudioAction::FetchTtsVoices {
                    provider: _,
                    base_url,
                    api_key,
                } => {
                    self.video_studio.tts_busy = true;
                    self.video_studio.tts_status = "正在拉取云端音色列表…".to_owned();
                    self.queue(
                        Section::Video,
                        "video_tts_voices",
                        ApiCall::VideoTtsVoices { base_url, api_key },
                    );
                }
                crate::video_studio::VideoStudioAction::SynthesizeTtsVoiceover {
                    project_id,
                    provider,
                    base_url,
                    api_key,
                    voice_id,
                    model_id,
                    script,
                    speed,
                    attach_subtitles,
                    replace_subtitles,
                } => {
                    self.video_studio.tts_busy = true;
                    self.video_studio.tts_status = "正在合成 AI 配音并自动打轴字幕…".to_owned();
                    let payload = serde_json::json!({
                        "provider": provider,
                        "text": script,
                        "baseUrl": base_url,
                        "apiKey": api_key,
                        "voiceId": voice_id,
                        "modelId": model_id,
                        "speed": speed,
                        "startMs": self.video_studio.playhead_ms,
                        "volume": 1.0,
                        "attachSubtitles": attach_subtitles,
                        "replaceSubtitles": replace_subtitles,
                    });
                    self.queue(
                        Section::Video,
                        "video_tts_voiceover",
                        ApiCall::VideoTtsVoiceover { project_id, payload },
                    );
                }
            }
        }
        // 在预览帧环就绪或非剪辑台页签时再补拉图库缩略图，AI 页优先静图缩略图。
        let preview_stats = self.video_preview.stats();
        let allow_thumbs = self.video_studio.active_tab != crate::video_studio::VideoSubTab::Timeline
            || !preview_stats.strip_loading
            || preview_stats.cached_video_frames > 0
            || self.video_monitor_tex.is_some()
            || self.video_project_views.is_empty();
        if allow_thumbs {
            let mut order: Vec<usize> = (0..self.gallery_items.len().min(12)).collect();
            if self.video_studio.active_tab == crate::video_studio::VideoSubTab::AiVideo {
                order.sort_by_key(|&i| {
                    usize::from(self.gallery_items[i].item.media_type.starts_with("video/"))
                });
            }
            for idx in order {
                self.queue_gallery_thumbnail(idx);
            }
        }
    }

    /// 纯 Rust 60fps 月光钢琴卷帘 MIDI 编曲工坊页面。
    fn draw_midi(&mut self, ui: &mut egui::Ui) {
        let video_targets: Vec<crate::midi_studio::MidiVideoTarget<'_>> = self
            .video_project_views
            .iter()
            .map(|p| crate::midi_studio::MidiVideoTarget {
                id: p.id.as_str(),
                name: p.name.as_str(),
            })
            .collect();
        let meter = self.audio_engine.meter();
        let is_playing = self.audio_engine.is_clip_playing();
        let playback_ms = self.audio_engine.clip_position_ms().unwrap_or(0);
        let ctx = crate::midi_studio::MidiStudioContext {
            projects: &self.midi_projects,
            selected_project_id: (!self.selected_midi_project_id.is_empty())
                .then_some(self.selected_midi_project_id.as_str()),
            templates: &self.midi_templates,
            video_targets: &video_targets,
            is_playing,
            playback_ms,
            is_rendering: self.midi_rendering,
            meter_left: meter.left_rms.max(meter.left_peak * 0.72),
            meter_right: meter.right_rms.max(meter.right_peak * 0.72),
            status_banner: (!self.midi_status_banner.is_empty()).then_some(self.midi_status_banner.as_str()),
        };
        let actions = crate::midi_studio::draw_midi_studio(ui, &mut self.midi_studio, &ctx);
        for action in actions {
            match action {
                crate::midi_studio::MidiStudioAction::RefreshProjects => {
                    self.queue(Section::Midi, "midi_templates", ApiCall::MidiTemplates);
                    self.queue(Section::Midi, "midi_projects", ApiCall::MidiProjects);
                    self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                }
                crate::midi_studio::MidiStudioAction::CreateProject { name, bpm, template_id } => {
                    self.queue(
                        Section::Midi,
                        "midi_create",
                        ApiCall::MidiCreate {
                            name,
                            bpm: Some(bpm),
                            template_id,
                        },
                    );
                }
                crate::midi_studio::MidiStudioAction::SelectProject { id } => {
                    if self.selected_midi_project_id != id {
                        self.audio_engine.stop_clip();
                        self.selected_midi_project_id = id;
                    }
                }
                crate::midi_studio::MidiStudioAction::DeleteProject { id } => {
                    self.queue(Section::Midi, "midi_delete", ApiCall::MidiDelete { project_id: id });
                }
                crate::midi_studio::MidiStudioAction::SaveProject { project_id, payload } => {
                    self.midi_cached_audio_fingerprint = None;
                    self.queue(
                        Section::Midi,
                        "midi_save",
                        ApiCall::MidiSave { project_id, payload },
                    );
                }
                crate::midi_studio::MidiStudioAction::UndoProject { project_id } => {
                    self.midi_cached_audio_fingerprint = None;
                    self.queue(Section::Midi, "midi_undo", ApiCall::MidiUndo { project_id });
                }
                crate::midi_studio::MidiStudioAction::RedoProject { project_id } => {
                    self.midi_cached_audio_fingerprint = None;
                    self.queue(Section::Midi, "midi_redo", ApiCall::MidiRedo { project_id });
                }
                crate::midi_studio::MidiStudioAction::PreviewNote {
                    instrument,
                    pitch,
                    velocity,
                    duration_ms,
                    pan,
                } => {
                    let inst = crate::audio_engine::AudioSynthInstrument::from_slug(&instrument);
                    self.audio_engine
                        .trigger_note(inst, pitch, velocity, duration_ms, pan);
                }
                crate::midi_studio::MidiStudioAction::RenderAndPlay {
                    project_id,
                    start_ms,
                    loop_range_ms,
                } => {
                    let clip_key = format!("midi:{project_id}");
                    let fingerprint = self
                        .midi_projects
                        .iter()
                        .find(|p| p.id == project_id)
                        .map(|p| format!("{}:{}", p.id, p.updated_at));
                    if fingerprint.is_some()
                        && fingerprint == self.midi_cached_audio_fingerprint
                        && self.audio_engine.has_clip(&clip_key)
                    {
                        self.audio_engine.play_clip(&clip_key, start_ms, 0.95, loop_range_ms);
                    } else {
                        self.midi_rendering = true;
                        self.midi_pending_play = Some((project_id.clone(), start_ms, loop_range_ms));
                        self.midi_status_banner = "正在合成 48kHz 立体声试听音频…".to_owned();
                        self.queue(
                            Section::Midi,
                            "midi_render_wav",
                            ApiCall::MidiRenderWavJson { project_id },
                        );
                    }
                }
                crate::midi_studio::MidiStudioAction::StopPlayback => {
                    self.audio_engine.stop_clip();
                    self.midi_pending_play = None;
                }
                crate::midi_studio::MidiStudioAction::ExportMid {
                    project_id,
                    destination,
                } => {
                    self.queue(
                        Section::Midi,
                        "midi_export_mid",
                        ApiCall::MidiExportMid {
                            project_id,
                            destination,
                        },
                    );
                }
                crate::midi_studio::MidiStudioAction::ImportMid { file } => {
                    let name = file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                    self.queue(
                        Section::Midi,
                        "midi_import_mid",
                        ApiCall::MidiImportMid { name, file },
                    );
                }
                crate::midi_studio::MidiStudioAction::SendToVideo {
                    midi_project_id,
                    video_project_id,
                    start_ms,
                    volume,
                } => {
                    self.midi_status_banner = "正在渲染配乐并送入视频工坊 A1 音轨…".to_owned();
                    self.queue(
                        Section::Midi,
                        "midi_send_to_video",
                        ApiCall::MidiSendToVideo {
                            project_id: midi_project_id,
                            video_project_id,
                            start_ms,
                            volume,
                        },
                    );
                }
            }
        }
    }

    fn draw_timeline(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("时间线").strong().color(MUTED));
            ui.label(
                RichText::new(format!("缩放 {:.1} 倍", self.timeline_zoom))
                    .small()
                    .color(MUTED),
            );
        });
        let clips = selected_project_clips(&self.video_projects, &self.selected_project_id);
        if clips.is_empty() {
            ui.label(RichText::new("Core 尚未返回片段时间线。").color(WARN));
            return;
        }
        egui::ScrollArea::horizontal()
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for clip in clips {
                        let duration = clip.end_ms.saturating_sub(clip.start_ms).max(1000) as f32;
                        let width =
                            (duration / 1000.0 * 44.0 * self.timeline_zoom).clamp(126.0, 520.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(width, 62.0), egui::Sense::click());
                        ui.painter().rect_filled(rect, 4.0, PANEL_ALT);
                        ui.painter().rect_stroke(
                            rect,
                            4.0,
                            Stroke::new(1.0_f32, ACCENT),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.left_top() + Vec2::new(9.0, 9.0),
                            egui::Align2::LEFT_TOP,
                            clip.name,
                            egui::FontId::proportional(13.0),
                            TEXT,
                        );
                        ui.painter().text(
                            rect.left_bottom() + Vec2::new(9.0, -8.0),
                            egui::Align2::LEFT_BOTTOM,
                            format!("{}–{} ms", clip.start_ms, clip.end_ms),
                            egui::FontId::monospace(11.0),
                            MUTED,
                        );
                    }
                });
            });
    }

    fn draw_dsh_pairing(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("复制给 DSH").on_hover_text("复制 Core API 配对码").clicked() {
                // ★ 三种失败要说三句话，不能揉成一句。
                //
                //   原来这里是：读不到凭据 → `unwrap_or_default()` → 空串
                //   → 格式校验失败 → 统一显示「请先用当前 Windows 账户启动 Studio Core」。
                //
                //   问题是 Core **可能正在跑**，只是凭据读不出来（换了 Windows 账户、
                //   凭据被清理、keyring 服务异常）。这时那句提示把人支去重开 Core，
                //   他开了还是不行，而真正的原因（读不到凭据）一个字都没说。
                //
                //   所以这里把「读」和「校验」拆开，各说各的。
                let mut pairing_token = windows_studio_token("core-api-token")
                    .map(|mut token| std::mem::take(&mut *token));
                self.pairing_feedback = Some(match pairing_token.as_mut() {
                    None => concat!("读不到 Core 的配对凭据。Core 可能没在这台机器上启动过，",
                        "或当前 Windows 账户与启动它的账户不同。"),
                    Some(token) if token.trim().is_empty() => {
                        "配对凭据是空的。请重启一次 Studio Core，让它重新生成。"
                    }
                    Some(token) => match take_core_api_pairing_token(token) {
                        Some(token) => {
                            ui.ctx().copy_text(token.to_string());
                            "已复制。请粘贴到 DSH 主机凭据，然后清空剪贴板。"
                        }
                        None => "配对凭据格式不符（应为 studio_ 开头 + 32 位十六进制）。请重启一次 Studio Core。",
                    },
                });
                // 用完立刻清掉，别让它留在内存里。
                if let Some(mut token) = pairing_token {
                    token.zeroize();
                }
            }
            if let Some(feedback) = self.pairing_feedback {
                ui.label(feedback);
            }
        });
    }

    fn draw_image_gen_import(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("从 DSH Image Gen 导入渠道")
            .id_salt("image_gen_profile_import")
            .show(ui, |ui| {
                ui.label(RichText::new("粘贴 studio_preview_image_gen_profile 返回的 JSON。填入草稿后，使用「保存渠道信息」提交。凭据不会导入。请在 Studio 单独保存服务商密钥到 Windows Credential Manager。").small().color(MUTED));
                if ui.add(egui::TextEdit::multiline(&mut self.image_gen_import_json).background_color(theme::GLASS_LO).text_color(TEXT)
                    .password(true)
                    .desired_width(ui.available_width())
                    .desired_rows(5)
                    .char_limit(256 * 1024)
                    .hint_text("粘贴预览 JSON（内容隐藏）")).changed() {
                    self.image_gen_import_error = None;
                }
                if ui.add_enabled(!self.image_gen_import_json.trim().is_empty(), egui::Button::new("填入渠道草稿")).clicked() {
                    let json = Zeroizing::new(std::mem::take(&mut self.image_gen_import_json));
                    match parse_image_gen_profile(&json) {
                        Ok((mut draft, source_configured)) => {
                            draft.credential_configured = self.profiles.iter()
                                .find(|saved| saved.id == draft.id && saved.base_url == draft.base_url)
                                .and_then(|saved| saved.credential_configured);
                            self.selected_profile_id = draft.id.clone();
                            self.image_model = draft.model.clone();
                            self.profile_draft = draft;
                            self.provider_credential.zeroize();
                            self.pending_credential_save = None;
                            self.new_model_id.clear();
                            self.clear_profile_editor_caches();
                            self.reset_cloud_image_selections();
                            self.image_gen_import_source = Some(source_configured);
                            self.image_gen_import_error = None;
                        }
                        Err(message) => self.image_gen_import_error = Some(message),
                    }
                }
                if let Some(message) = self.image_gen_import_error {
                    ui.colored_label(ERR, message);
                }
            });
        if let Some(source) = self.image_gen_import_source {
            let status = if source { "已配置" } else { "未配置" };
            ui.label(RichText::new(format!("已填入草稿 · DSH 源密钥状态 {status}")).small().color(MUTED));
        }
    }

    fn clear_profile_editor_caches(&mut self) {
        self.model_sizes.clear();
        self.model_qualities.clear();
        self.model_formats.clear();
        self.model_size_tables.clear();
        self.model_extra_bodies.clear();
        self.invalid_model_json.clear();
    }

    fn clear_model_editor_cache(&mut self, model: &str) {
        self.model_sizes.remove(model);
        self.model_qualities.remove(model);
        self.model_formats.remove(model);
        self.model_size_tables.remove(model);
        let prefix = format!("{model}:");
        self.invalid_model_json.retain(|key| !key.starts_with(&prefix));
    }

    fn reset_cloud_image_selections(&mut self) {
        self.image_size.clear();
        self.image_ratio.clear();
        self.image_tier.clear();
        self.use_custom_size = false;
        self.image_quality.clear();
        self.image_format.clear();
        self.gif_mode = false;
    }

    /// 为渠道草稿中的某个模型补全推荐能力（若尚未登记或当前缺少核心尺寸表），并清理其编辑器缓存。
    fn ensure_draft_model_capabilities(&mut self, model_id: &str) {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return;
        }
        let provider = canonical_provider_slug(&self.profile_draft.provider)
            .or_else(|| infer_provider_from_base_url(&self.profile_draft.base_url))
            .unwrap_or("openai-compat");
        let updated = match self.profile_draft.models.get(model_id) {
            Some(existing) if is_blank_model_capabilities(existing) => {
                Some(merge_recommended_model_capabilities(existing, provider, model_id))
            }
            Some(_) => None,
            None => Some(recommended_model_capabilities(provider, model_id)),
        };
        if let Some(cap) = updated {
            self.profile_draft.models.insert(model_id.to_owned(), cap);
            self.clear_model_editor_cache(model_id);
        }
    }

    /// 本地智能补全当前渠道草稿，并返回简明中文变更说明列表。
    fn auto_complete_profile_draft(&mut self) -> Vec<String> {
        let (notes, refreshed_models) =
            auto_complete_profile(&mut self.profile_draft, &self.profiles);
        for model in refreshed_models {
            self.clear_model_editor_cache(&model);
        }
        notes
    }

    /// 一步保存渠道信息；若密钥输入框非空，则暂存到 `pending_credential_save` 并在渠道保存成功后自动续写密钥。
    fn submit_profile_save(&mut self, require_credential: bool) -> bool {
        let notes = self.auto_complete_profile_draft();
        let id = self.profile_draft.id.trim().to_owned();
        if !is_valid_profile_id(&id) {
            self.save_status =
                "保存失败：渠道 ID 须由 1–128 位字母、数字、点、下划线或连字符组成，且以字母或数字开头。"
                    .to_owned();
            return false;
        }
        if self.profile_draft.base_url.trim().is_empty() {
            self.save_status =
                "保存失败：请先填写服务地址（例如 https://api.example.com/v1）。".to_owned();
            return false;
        }
        if let Err(reason) = is_valid_profile_base_url(&self.profile_draft.base_url) {
            self.save_status = format!("保存失败：{reason}。");
            return false;
        }
        if self.profile_draft.model.trim().is_empty() {
            self.save_status =
                "保存失败：请先填写默认图片模型，或点击「拉取模型列表」选择模型。".to_owned();
            return false;
        }
        let trimmed_key = self.provider_credential.trim().to_owned();
        if require_credential && trimmed_key.is_empty() {
            self.save_status = "请先在上方输入框填写服务商密钥。".to_owned();
            return false;
        }
        let has_pending_key = !trimmed_key.is_empty();
        if has_pending_key {
            self.provider_credential.zeroize();
            self.pending_credential_save = Some((id.clone(), Zeroizing::new(trimmed_key)));
        }
        let update = ProfileUpdate {
            label: self.profile_draft.label.clone(),
            provider: self.profile_draft.provider.clone(),
            base_url: self.profile_draft.base_url.clone(),
            model: self.profile_draft.model.clone(),
            text_model: self.profile_draft.text_model.clone(),
            models: self.profile_draft.models.clone(),
        };
        self.selected_profile_id = id.clone();
        self.last_saved_profile_id = Some(id.clone());
        self.sync_draft_on_profiles_refresh = true;
        self.queue(
            Section::Profiles,
            "profile_save",
            ApiCall::SaveProfile {
                id,
                profile: update,
            },
        );
        self.save_status = match (notes.is_empty(), has_pending_key) {
            (false, true) => format!("已自动完善（{}），正在保存渠道并写入密钥…", notes.join("；")),
            (false, false) => format!("已自动完善（{}），正在保存渠道…", notes.join("；")),
            (true, true) => "正在保存渠道信息并写入密钥…".to_owned(),
            (true, false) => "正在保存渠道信息…".to_owned(),
        };
        true
    }

    /// 渠道信息卡顶部的月光玻璃「就绪体检条」，实时检查 4 项关键条件。
    fn draw_profile_readiness_bar(&self, ui: &mut egui::Ui) {
        let pending_key = !self.provider_credential.trim().is_empty()
            || self
                .pending_credential_save
                .as_ref()
                .is_some_and(|(id, _)| id == self.profile_draft.id.trim());
        let report = evaluate_profile_readiness(&self.profile_draft, &self.profiles, pending_key);
        let (fill, border, headline_color) = if report.all_ready {
            (
                Color32::from_rgba_unmultiplied(110, 224, 190, 22),
                Color32::from_rgba_unmultiplied(110, 224, 190, 96),
                OK,
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(240, 200, 120, 18),
                Color32::from_rgba_unmultiplied(240, 200, 120, 96),
                WARN,
            )
        };
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(&report.headline)
                        .size(12.0)
                        .strong()
                        .color(headline_color),
                );
                ui.add_space(5.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(12.0, 4.0);
                    let checks = [
                        (report.provider_ok, false, report.provider_note.as_str()),
                        (report.base_url_ok, false, report.base_url_note.as_str()),
                        (report.model_ok, false, report.model_note.as_str()),
                        (
                            report.credential_saved,
                            report.credential_pending,
                            report.credential_note.as_str(),
                        ),
                    ];
                    for (ok, pending, label) in checks {
                        let color = if ok {
                            OK
                        } else if pending {
                            ACCENT
                        } else {
                            WARN
                        };
                        let prefix = if ok {
                            "✓ "
                        } else if pending {
                            "● "
                        } else {
                            "! "
                        };
                        ui.label(
                            RichText::new(format!("{prefix}{label}"))
                                .size(11.0)
                                .color(color),
                        );
                    }
                });
            });
    }

    fn draw_profiles(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(theme::GLASS_LO)
            .stroke(Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(236, 232, 255, 26)))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("持久化挂载目录 (dataDir)")
                            .strong()
                            .size(theme::text::CAPTION)
                            .color(TEXT),
                    );
                    match self.core_data_dir.as_deref() {
                        Some(dir) => {
                            ui.label(RichText::new(dir).monospace().size(theme::text::CAPTION).color(OK));
                            if ui.small_button("复制路径").clicked() {
                                ui.ctx().copy_text(dir.to_owned());
                            }
                        }
                        None => {
                            ui.label(
                                RichText::new("尚未同步（请点击顶栏「刷新」或确认 Core 服务在线）")
                                    .size(theme::text::CAPTION)
                                    .color(WARN),
                            );
                        }
                    }
                    ui.label(
                        RichText::new("· 优先级：CREATIVE_STUDIO_HOME → home-pointer.json → 默认 AppData")
                            .size(theme::text::MICRO)
                            .color(MUTED),
                    );
                });
            });
        ui.add_space(6.0);
        if !self.save_status.is_empty() {
            let tone = if self.save_status.contains("失败")
                || self.save_status.contains("无法")
                || self.save_status.contains("请先")
                || self.save_status.contains("尚未")
            {
                WARN
            } else {
                OK
            };
            ui.label(RichText::new(&self.save_status).size(theme::text::CAPTION).color(tone));
            ui.add_space(4.0);
        }
        ui.horizontal_wrapped(|ui| {
            self.draw_dsh_pairing(ui);
            ui.separator();
            if ui.button("加载渠道").clicked() {
                self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
            }
            // 中转站往往要配好几家（同一个 openai-compat 协议，不同端点与模型）。
            // 一次建出 3 个空槽位，比来回点「新建 → 填 → 保存」三次省事，
            // 也提醒用户「兼容渠道是可以有多条的」。
            if ui.button("加 3 个兼容渠道").clicked() {
                // 只建草稿，不立刻落库。
                // ★ 踩过：一开始直接发 SaveProfile，结果 Core 回 400
                //   「profile label and model are required」——新建的渠道还没填模型，
                //   必然被拒。落库要等用户填完点「保存渠道信息」。
                for _ in 0..3 {
                    let id = next_profile_id(&self.profiles);
                    let mut draft = Profile { id: id.clone(), ..Profile::default() };
                    draft.provider = "openai-compat".to_owned();
                    draft.label = format!("兼容渠道 {}", id.rsplit('-').next().unwrap_or("1"));
                    self.profiles.push(draft.clone());
                    self.selected_profile_id = id;
                    self.profile_draft = draft;
                }
                self.provider_credential.zeroize();
                self.pending_credential_save = None;
                self.discovered_models.clear();
                self.clear_profile_editor_caches();
            }
            if ui.button("新建渠道").clicked() {
                self.image_gen_import_source = None;
                // ★ id 必须每次不同。原来固定写 "new-profile"：建第二个渠道时
                // 会直接覆盖掉第一个 —— 而 openai 兼容中转站往往要配好几家。
                self.profile_draft = Profile {
                    id: next_profile_id(&self.profiles),
                    label: String::new(),
                    provider: "openai-compat".to_owned(),
                    ..Profile::default()
                };
                self.selected_profile_id = self.profile_draft.id.clone();
                self.provider_credential.zeroize();
                self.pending_credential_save = None;
                self.discovered_models.clear();
                self.clear_profile_editor_caches();
            }
            ui.label(
                RichText::new("密钥仅写入 Core；配对码仅供桌面端使用")
                    .size(theme::text::CAPTION)
                    .color(MUTED),
            );
        });
        ui.add_space(4.0);
        self.draw_image_gen_import(ui);
        ui.add_space(6.0);
        let total_w = ui.available_width().max(520.0);
        let left_w = 228.0_f32;
        let right_w = (total_w - left_w - 14.0).max(320.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(left_w, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card().show(ui, |ui| {
                    ui.set_min_width((left_w - 34.0).max(160.0));
                    ui.label(RichText::new("已保存渠道").size(13.0).strong().color(TEXT));
                    ui.separator();
                    if self.profiles.is_empty() {
                        ui.label(
                            RichText::new("还没有渠道 —— 云端生图需要先配一个")
                                .size(12.0)
                                .color(WARN),
                        );
                        ui.label(
                            RichText::new("点上方「新建渠道」，选服务商、填服务地址和模型、粘一次密钥，就能出图了。")
                                .size(11.0)
                                .color(FAINT),
                        );
                        if ui.button("新建第一个渠道").clicked() {
                            self.image_gen_import_source = None;
                            self.profile_draft = Profile {
                                id: next_profile_id(&self.profiles),
                                provider: "openai-compat".to_owned(),
                                ..Profile::default()
                            };
                            self.selected_profile_id = self.profile_draft.id.clone();
                            self.provider_credential.zeroize();
                            self.pending_credential_save = None;
                            self.discovered_models.clear();
                            self.clear_profile_editor_caches();
                        }
                    }
                    let mut clicked_profile: Option<Profile> = None;
                    for profile in &self.profiles {
                        let selected = self.selected_profile_id == profile.id;
                        let title = if profile.label.is_empty() {
                            profile.id.clone()
                        } else {
                            format!("{} · {}", profile.label, profile.id)
                        };
                        if theme::pill_button(ui, &truncate_chars(&title, 20), selected, Vec2::new(ui.available_width(), 34.0)).clicked() {
                            clicked_profile = Some(profile.clone());
                        }
                        ui.add_space(4.0);
                    }
                    if let Some(profile) = clicked_profile {
                        self.image_gen_import_source = None;
                        self.selected_profile_id = profile.id.clone();
                        self.image_model = if !profile.model.trim().is_empty() {
                            profile.model.clone()
                        } else {
                            profile.models.keys().next().cloned().unwrap_or_default()
                        };
                        self.profile_draft = profile;
                        self.provider_credential.zeroize();
                        self.pending_credential_save = None;
                        self.discovered_models.clear();
                        self.clear_profile_editor_caches();
                        self.reset_cloud_image_selections();
                    }
                    self.draw_result(ui, "profiles");
                    self.draw_result(ui, "profile_save");
                });
            });
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(Vec2::new(right_w, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card().show(ui, |ui| {
                    ui.set_min_width((right_w - 34.0).max(280.0));
                    ui.label(RichText::new("渠道信息").size(13.0).strong().color(TEXT));
                    ui.separator();
                    self.draw_profile_readiness_bar(ui);
                    ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("ID");
                    ui.add_sized(
                        [260.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.id).background_color(theme::GLASS_LO).text_color(TEXT),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("名称");
                    ui.add_sized(
                        [340.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.label)
                            .background_color(theme::GLASS_LO)
                            .text_color(TEXT)
                            .hint_text("留空将按服务商与域名自动生成"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("服务商");
                    // 原来这里是自由文本框：用户得自己敲 "dashscope" 这种字符串，
                    // 敲错也看不出来，而 Core 侧其实有完整的七家枚举。改成下拉，
                    // 选中顺手把该家的默认端点与模型填上，切家时若仍是前一家预设值也一并切换。
                    let current = self.profile_draft.provider.clone();
                    let canonical_current = canonical_provider_slug(&current).unwrap_or(current.as_str());
                    let shown = provider_display_name(canonical_current);
                    let mut chosen: Option<&str> = None;
                    egui::ComboBox::from_id_salt("profile_provider")
                        .width(320.0)
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (key, label, endpoint, model) in PROVIDER_PRESETS {
                                if ui.selectable_label(canonical_current == *key, *label).clicked() {
                                    chosen = Some(key);
                                    let _ = (endpoint, model);
                                }
                            }
                        });
                    if let Some(key) = chosen {
                        self.profile_draft.provider = key.to_owned();
                        if let Some((_, _, endpoint, model)) = provider_preset(key) {
                            let current_url = self.profile_draft.base_url.trim();
                            let url_is_preset = !current_url.is_empty()
                                && PROVIDER_PRESETS
                                    .iter()
                                    .any(|(_, _, preset_ep, _)| !preset_ep.is_empty() && *preset_ep == current_url);
                            if current_url.is_empty() || url_is_preset {
                                self.profile_draft.base_url = endpoint.to_owned();
                            }
                            let current_model = self.profile_draft.model.trim();
                            let model_is_preset = !current_model.is_empty()
                                && PROVIDER_PRESETS
                                    .iter()
                                    .any(|(_, _, _, preset_m)| !preset_m.is_empty() && *preset_m == current_model);
                            if current_model.is_empty() || model_is_preset {
                                self.profile_draft.model = model.to_owned();
                            }
                        }
                    }
                    if canonical_provider_slug(&current).is_none() {
                        ui.label(RichText::new("未识别的服务商，保存或点击自动完善将自动识别").size(10.5).color(WARN));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("服务地址");
                    ui.add_sized(
                        [480.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.base_url).background_color(theme::GLASS_LO).text_color(TEXT)
                            .hint_text("https://api.example.com/v1（可只填域名，保存时自动补全）"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("图片模型");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.model)
                            .background_color(theme::GLASS_LO)
                            .text_color(TEXT)
                            .hint_text("填模型名或点下方拉取模型列表"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("文本模型");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(
                            self.profile_draft.text_model.get_or_insert_with(String::new),
                        )
                        .background_color(theme::GLASS_LO)
                        .text_color(TEXT)
                        .hint_text("可选，用于提示词扩写"),
                    );
                });
                if self.profile_draft.text_model.as_deref() == Some("") {
                    self.profile_draft.text_model = None;
                }
                let imported_endpoint_conflict = self.image_gen_import_source.is_some()
                    && self.profiles.iter().any(|saved| {
                        saved.id == self.profile_draft.id.trim()
                            && parse_image_gen_profile_url(&saved.base_url) != Some(self.profile_draft.base_url.clone())
                    });
                let configured = self
                    .profile_draft
                    .credential_configured
                    .map(|v| {
                        if v {
                            "已在 Core 中配置"
                        } else {
                            "尚未在 Core 中配置"
                        }
                    })
                    .unwrap_or("尚未保存到 Core");
                ui.horizontal(|ui| {
                    ui.label("服务商密钥");
                    ui.add_sized(
                        [320.0, 26.0],
                        egui::TextEdit::singleline(&mut self.provider_credential).background_color(theme::GLASS_LO).text_color(TEXT)
                            .password(true)
                            .hint_text("粘贴密钥后可直接点下方「保存渠道并写入密钥」"),
                    );
                    let draft_saved_in_core = self.profiles.iter().any(|saved| {
                        saved.id == self.profile_draft.id.trim()
                            && saved.credential_configured.is_some()
                    });
                    let can_save_credential = !self.provider_credential.trim().is_empty()
                        && self.invalid_model_json.is_empty()
                        && !imported_endpoint_conflict;
                    let save_key_label = if draft_saved_in_core {
                        "保存密钥"
                    } else {
                        "保存渠道并写密钥"
                    };
                    let mut save_button = ui.add_enabled(can_save_credential, egui::Button::new(save_key_label));
                    if !draft_saved_in_core {
                        save_button = save_button.on_hover_text(
                            "渠道尚未入库；点击将先自动完善并保存渠道，再自动写入密钥",
                        );
                    }
                    if save_button.clicked() {
                        if draft_saved_in_core {
                            let id = self.profile_draft.id.trim().to_owned();
                            let trimmed = self.provider_credential.trim().to_owned();
                            self.provider_credential.zeroize();
                            if !id.is_empty() && !trimmed.is_empty() {
                                self.last_saved_profile_id = Some(id.clone());
                                self.sync_draft_on_profiles_refresh = true;
                                self.save_status = "正在写入服务商密钥…".to_owned();
                                self.queue(
                                    Section::Profiles,
                                    "provider_credential_save",
                                    ApiCall::SaveProfileCredential {
                                        id,
                                        credential: Zeroizing::new(trimmed),
                                    },
                                );
                            }
                        } else {
                            self.submit_profile_save(true);
                        }
                    }
                    if ui.add_enabled(self.profile_draft.credential_configured == Some(true), egui::Button::new("清除密钥")).clicked() {
                        let id = self.profile_draft.id.trim().to_owned();
                        if !id.is_empty() {
                            self.last_saved_profile_id = Some(id.clone());
                            self.sync_draft_on_profiles_refresh = true;
                            self.queue(Section::Profiles, "provider_credential_clear", ApiCall::ClearProfileCredential { id });
                        }
                    }
                    let can_probe = draft_saved_in_core && !self.channel_testing;
                    let probe_label = if self.channel_testing { "探测中…" } else { "测试连通" };
                    if ui
                        .add_enabled(can_probe, egui::Button::new(probe_label))
                        .on_hover_text("使用已保存的渠道地址与密钥实时探测上游模型接口，返回状态码与延迟")
                        .clicked()
                    {
                        let id = self.profile_draft.id.trim().to_owned();
                        if !id.is_empty() {
                            self.channel_testing = true;
                            self.channel_test_result = None;
                            self.queue(
                                Section::Profiles,
                                "profile_test",
                                ApiCall::TestChannel { profile_id: id },
                            );
                        }
                    }
                });
                if let Some((reachable, status_code, latency_ms, detail)) = &self.channel_test_result {
                    ui.add_space(4.0);
                    let (badge_col, prefix) = if *reachable {
                        (OK, "✓ 连通正常")
                    } else {
                        (ERR, "✗ 连接异常")
                    };
                    let status_part = status_code
                        .map(|c| format!(" · HTTP {c}"))
                        .unwrap_or_default();
                    ui.label(
                        RichText::new(format!("{prefix}{status_part} · {latency_ms} ms · {detail}"))
                            .size(theme::text::CAPTION)
                            .color(badge_col),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(configured).color(
                        if self.profile_draft.credential_configured == Some(true) { OK } else { WARN },
                    ));
                    if !self.provider_credential.trim().is_empty() {
                        ui.label(
                            RichText::new("· 密钥已填入，保存渠道时将自动一并写入")
                                .size(theme::text::MICRO)
                                .color(ACCENT),
                        );
                    }
                });
                self.draw_result(ui, "provider_credential_save");
                self.draw_result(ui, "provider_credential_clear");
                ui.add_space(12.0);
                ui.label(
                    RichText::new("按模型配置能力")
                        .strong()
                        .color(MUTED),
                );
                let keys: Vec<String> = self.profile_draft.models.keys().cloned().collect();
                let mut remove = Vec::new();
                for model in keys {
                    if let Some(cap) = self.profile_draft.models.get_mut(&model) {
                        ui.add_space(6.0);
                        theme::glass_sunken().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&model).monospace().strong().color(theme::ACCENT));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("移除").clicked() {
                                        remove.push(model.clone());
                                    }
                                    ui.checkbox(&mut cap.edit_support, "编辑");
                                    ui.checkbox(&mut cap.gif_support, "GIF 动图");
                                    ui.checkbox(&mut cap.supports_custom_size, "自定义尺寸");
                                });
                            });
                            ui.add_space(6.0);
                            let field_w = ((ui.available_width() - 16.0) / 3.0).max(110.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let sizes = self
                                    .model_sizes
                                    .entry(model.clone())
                                    .or_insert_with(|| cap.sizes.join(", "));
                                ui.add_sized(
                                    [field_w, 26.0],
                                    egui::TextEdit::singleline(sizes).background_color(theme::GLASS_LO).text_color(TEXT)
                                        .hint_text("尺寸，使用逗号分隔"),
                                );
                                cap.sizes = split_list(sizes);
                                let qualities = self
                                    .model_qualities
                                    .entry(model.clone())
                                    .or_insert_with(|| cap.qualities.join(", "));
                                ui.add_sized(
                                    [field_w, 26.0],
                                    egui::TextEdit::singleline(qualities).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("质量选项"),
                                );
                                cap.qualities = split_list(qualities);
                                let formats = self
                                    .model_formats
                                    .entry(model.clone())
                                    .or_insert_with(|| cap.output_formats.join(", "));
                                ui.add_sized(
                                    [field_w, 26.0],
                                    egui::TextEdit::singleline(formats).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("输出格式"),
                                );
                                cap.output_formats = split_list(formats);
                            });
                            ui.add_space(4.0);
                            ui.collapsing(format!("{model} 能力配置（JSON）"), |ui| {
                            ui.horizontal(|ui| {
                                ui.label("编辑请求格式");
                                let selected = cap.edit_format.as_deref().unwrap_or("multipart（默认）");
                                egui::ComboBox::from_id_salt(("edit-format", &model))
                                    .selected_text(selected)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut cap.edit_format, None, "multipart（默认）");
                                        ui.selectable_value(&mut cap.edit_format, Some("jsonImageUrlArray".to_owned()), "jsonImageUrlArray");
                                        ui.selectable_value(&mut cap.edit_format, Some("formReferenceImages".to_owned()), "formReferenceImages");
                                    });
                            });
                            ui.label(RichText::new("sizeTable · 宽高比 → 规格 → 实际尺寸").color(MUTED));
                            let size_key = format!("{model}:sizeTable");
                            let size_json = self.model_size_tables.entry(model.clone()).or_insert_with(|| {
                                serde_json::to_string_pretty(&cap.size_table).unwrap_or_else(|_| "{}".to_owned())
                            });
                            ui.add(
                                egui::TextEdit::multiline(size_json).background_color(theme::GLASS_LO).text_color(TEXT)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_rows(4)
                                    .hint_text("{\"1:1\":{\"standard\":\"1024x1024\"}}"),
                            );
                            match serde_json::from_str::<std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>>(size_json) {
                                Ok(table) => {
                                    cap.size_table = table;
                                    self.invalid_model_json.remove(&size_key);
                                }
                                Err(_) => {
                                    self.invalid_model_json.insert(size_key);
                                    ui.colored_label(ERR, "sizeTable JSON 格式错误");
                                }
                            }
                            ui.label(RichText::new("extraBody · JSON 原样交由 Core 校验").color(MUTED));
                            let extra_key = format!("{model}:extraBody");
                            let extra_json = self.model_extra_bodies.entry(model.clone()).or_insert_with(|| {
                                cap.extra_body.as_ref().map(|value| serde_json::to_string_pretty(value).unwrap_or_default()).unwrap_or_default()
                            });
                            ui.add(
                                egui::TextEdit::multiline(extra_json).background_color(theme::GLASS_LO).text_color(TEXT)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_rows(4)
                                    .hint_text("可选 JSON 对象"),
                            );
                            if extra_json.trim().is_empty() {
                                cap.extra_body = None;
                                self.invalid_model_json.remove(&extra_key);
                            } else {
                                match serde_json::from_str::<Value>(extra_json) {
                                    Ok(value) => {
                                        cap.extra_body = Some(value);
                                        self.invalid_model_json.remove(&extra_key);
                                    }
                                    Err(_) => {
                                        self.invalid_model_json.insert(extra_key);
                                        ui.colored_label(ERR, "extraBody JSON 格式错误");
                                    }
                                }
                            }
                            });
                        });
                    }
                }
                for model in remove {
                    self.profile_draft.models.remove(&model);
                    self.model_sizes.remove(&model);
                    self.model_qualities.remove(&model);
                    self.model_formats.remove(&model);
                    self.model_size_tables.remove(&model);
                    self.model_extra_bodies.remove(&model);
                    self.invalid_model_json.retain(|key| !key.starts_with(&format!("{model}:")));
                }
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [250.0, 26.0],
                        egui::TextEdit::singleline(&mut self.new_model_id).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("模型名称"),
                    );
                    // ★ 「拉取模型列表」：这是用户能不能用起来的关键一步。
                    //   他填了服务地址和密钥，却不知道这家支持哪些模型名 ——
                    //   让人手打模型名，等于让他在猜。
                    if ui.add_enabled(!self.model_discovering, egui::Button::new(
                        if self.model_discovering { "正在拉取…" } else { "拉取模型列表" },
                    )).clicked()
                    {
                        self.model_discovering = true;
                        let canonical = canonical_provider_slug(&self.profile_draft.provider)
                            .or_else(|| infer_provider_from_base_url(&self.profile_draft.base_url))
                            .unwrap_or("openai-compat");
                        let (normalized_url, _) =
                            normalize_profile_base_url(canonical, &self.profile_draft.base_url);
                        if !normalized_url.is_empty() {
                            self.profile_draft.base_url = normalized_url.clone();
                        }
                        let provider = if canonical == "openai-compat" {
                            None
                        } else {
                            Some(canonical.to_owned())
                        };
                        let key = if self.provider_credential.trim().is_empty() {
                            None
                        } else {
                            Some(self.provider_credential.trim().to_owned())
                        };
                        self.queue(
                            Section::Profiles,
                            "discover_models",
                            ApiCall::DiscoverModels {
                                base_url: self.profile_draft.base_url.clone(),
                                provider,
                                api_key: key,
                            },
                        );
                    }
                    if ui.button("添加模型行").clicked() && !self.new_model_id.trim().is_empty()
                    {
                        let model_id = self.new_model_id.trim().to_owned();
                        if self.profile_draft.model.trim().is_empty() {
                            self.profile_draft.model = model_id.clone();
                        }
                        self.ensure_draft_model_capabilities(&model_id);
                        self.new_model_id.clear();
                    }
                });
                // ★ 拉回来的模型名要**显示出来并且可点**。
                //   上一版把结果存进 discovered_models 就完了 —— 存了不渲染等于没做，
                //   用户点了按钮看到的是「什么也没发生」。
                if !self.discovered_models.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("拉取到 {} 个模型，点一下加入渠道：", self.discovered_models.len()))
                            .size(10.5)
                            .color(FAINT),
                    );
                    let models = self.discovered_models.clone();
                    let mut picked: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("discovered_models")
                        .max_height(120.0)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for model in models {
                                    let already = self.profile_draft.models.contains_key(&model);
                                    let label = if already { format!("{model} ✓") } else { model.clone() };
                                    if ui.small_button(label).clicked() && !already {
                                        picked = Some(model);
                                    }
                                }
                            });
                        });
                    if let Some(model) = picked {
                        // ★ 点候选模型时回填「图片模型」，并填充完整推荐能力（不再插入空壳）。
                        if self.profile_draft.model.trim().is_empty() {
                            self.profile_draft.model = model.clone();
                        }
                        self.ensure_draft_model_capabilities(&model);
                    }
                    ui.label(
                        RichText::new("拉不到时多半是：地址不通、密钥没权限，或这家中转站不提供 /v1/models。这时手填模型名即可。")
                            .size(9.5)
                            .color(FAINT),
                    );
                }
                ui.add_space(10.0);
                if !self.invalid_model_json.is_empty() {
                    ui.colored_label(ERR, "保存前请修正错误的 sizeTable 或 extraBody JSON。");
                }
                if imported_endpoint_conflict {
                    ui.colored_label(WARN, "同名渠道已绑定其他服务地址。请为导入草稿填写新的渠道 ID。");
                }
                let can_save_profile = self.invalid_model_json.is_empty() && !imported_endpoint_conflict;
                let save_label = if !self.provider_credential.trim().is_empty() {
                    "保存渠道并写入密钥"
                } else {
                    "保存渠道信息"
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if theme::primary_button(ui, save_label, can_save_profile, Vec2::new(186.0, 36.0)).clicked() {
                        self.submit_profile_save(false);
                    }
                    if theme::pill_button(ui, "自动完善配置", true, Vec2::new(136.0, 36.0))
                        .on_hover_text("自动识别服务商、规范服务地址、生成名称并补全模型比例与编辑能力")
                        .clicked()
                    {
                        let notes = self.auto_complete_profile_draft();
                        self.save_status = if notes.is_empty() {
                            "当前渠道配置已规范完整，无需额外补全。".to_owned()
                        } else {
                            format!("已自动完善：{}", notes.join("；"))
                        };
                    }
                });
                });
            });
        });
        ui.add_space(8.0);
        ui.label(RichText::new("渠道信息由 Core 保存；服务商密钥经凭据接口传递，桌面端不会读取或回显已保存的密钥。").small().color(MUTED));
    }

    fn draw_generated_assets(&mut self, ui: &mut egui::Ui) {
        let failed_downloads: Vec<_> = self
            .results
            .iter()
            .filter(|(label, result)| label.starts_with("asset_download:") && result.tone == ERR)
            .map(|(label, result)| (label.clone(), result.status.clone()))
            .collect();
        if self.generated_assets.is_empty() && failed_downloads.is_empty() {
            return;
        }
        ui.add_space(12.0);
        ui.separator();
        ui.label(RichText::new(format!("本次产物（{} 件）", self.generated_assets.len())).strong().color(MUTED));
        ui.add_space(4.0);
        let mut save_feedback: Option<String> = None;
        let mut edit_target: Option<(String, String, Option<String>, Option<String>)> = None;
        let mut toggle_fav: Option<String> = None;
        let mut delete_target: Option<(String, String)> = None;
        let mut regen_prompt: Option<(String, Option<String>)> = None;

        let cols = if self.generated_assets.len() > 1 && ui.available_width() > 540.0 { 2usize } else { 1usize };
        let col_w = ((ui.available_width() - 10.0 * (cols as f32 - 1.0)) / cols as f32).max(240.0);
        let snapshots: Vec<(String, String, String, String, PathBuf, usize, bool, Option<egui::TextureHandle>)> = self
            .generated_assets
            .iter()
            .map(|a| (
                a.job_id.clone(),
                a.asset_id.clone(),
                a.media_type.clone(),
                a.file_name.clone(),
                a.temp_path.clone(),
                a.byte_len,
                a.is_gif,
                a.texture.clone(),
            ))
            .collect();

        let now = Instant::now();
        let mut idx = 0usize;
        while idx < snapshots.len() {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for offset in 0..cols {
                    let pos = idx + offset;
                    if pos >= snapshots.len() {
                        break;
                    }
                    let (job_id, asset_id, media_type, file_name, temp_path, byte_len, is_gif, texture) = &snapshots[pos];
                    let key = format!("{job_id}:{asset_id}");
                    let meta = self.gallery_items.iter().find(|e| e.item.asset_id == *asset_id);
                    let meta_prompt = meta.and_then(|e| e.item.prompt.clone());
                    let meta_model = meta.and_then(|e| e.item.model.clone());
                    let model_note = meta
                        .map(|entry| {
                            let size = match (entry.item.width, entry.item.height) {
                                (Some(w), Some(h)) => format!("{w} × {h}"),
                                _ => "尺寸未知".to_owned(),
                            };
                            format!(
                                "{} · {} · {}",
                                entry.item.model.clone().unwrap_or_else(|| "未知来源".to_owned()),
                                size,
                                gallery_created_at(&entry.item.created_at)
                            )
                        })
                        .unwrap_or_else(|| format!("{media_type} · {byte_len} 字节"));

                    ui.allocate_ui_with_layout(Vec2::new(col_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        theme::glass_sunken().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(truncate_chars(file_name, 24)).strong().color(TEXT));
                                ui.label(RichText::new(format!("{byte_len} B")).small().color(FAINT));
                            });
                            ui.label(RichText::new(model_note).size(10.5).color(FAINT));
                            ui.add_space(4.0);

                            // 若为已解码的多帧 GIF，按实际帧延迟播放动画并给播控
                            if *is_gif {
                                if let Some(player) = self.gif_players.get_mut(&key) {
                                    if player.playing && player.frames.len() > 1 && now >= player.next_advance {
                                        player.current = (player.current + 1) % player.frames.len();
                                        let wait = player.frames[player.current].1;
                                        player.next_advance = now + wait;
                                    }
                                    if let Some((frame_tex, _)) = player.frames.get(player.current) {
                                        let max_w = (col_w - 28.0).clamp(180.0, 480.0);
                                        ui.add(egui::Image::new((frame_tex.id(), frame_tex.size_vec2())).max_size(Vec2::new(max_w, 340.0)));
                                        ui.horizontal(|ui| {
                                            if ui.small_button(if player.playing { "暂停" } else { "播放" }).clicked() {
                                                player.playing = !player.playing;
                                                player.next_advance = Instant::now() + player.frames[player.current].1;
                                            }
                                            if ui.small_button("上一帧").clicked() {
                                                player.playing = false;
                                                player.current = (player.current + player.frames.len() - 1) % player.frames.len();
                                            }
                                            if ui.small_button("下一帧").clicked() {
                                                player.playing = false;
                                                player.current = (player.current + 1) % player.frames.len();
                                            }
                                            ui.label(RichText::new(format!("{}/{} 帧", player.current + 1, player.frames.len())).size(10.5).color(theme::LAVENDER));
                                        });
                                    }
                                    ui.ctx().request_repaint_after(Duration::from_millis(40));
                                } else if let Some(tex) = texture {
                                    let max_w = (col_w - 28.0).clamp(180.0, 480.0);
                                    ui.add(egui::Image::new((tex.id(), tex.size_vec2())).max_size(Vec2::new(max_w, 340.0)));
                                    ui.label(RichText::new("GIF 原文件完整（正在准备动画帧或超过解码上限）").small().color(WARN));
                                }
                            } else if let Some(tex) = texture {
                                let max_w = (col_w - 28.0).clamp(180.0, 480.0);
                                ui.add(egui::Image::new((tex.id(), tex.size_vec2())).max_size(Vec2::new(max_w, 340.0)));
                            } else if media_type == "image/gif" {
                                ui.label(RichText::new("媒体类型标记为 GIF，但下载内容未通过 GIF 文件签名校验。").small().color(ERR));
                            } else {
                                ui.label(RichText::new("暂不可预览，仍可另存已下载的原文件。").color(WARN));
                            }

                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                if !*is_gif && media_type.starts_with("image/") && ui.button("继续编辑").clicked() {
                                    edit_target = Some((job_id.clone(), asset_id.clone(), meta_prompt.clone(), meta_model.clone()));
                                }
                                if ui.button("再画一张").clicked() {
                                    if let Some(p) = &meta_prompt {
                                        regen_prompt = Some((p.clone(), meta_model.clone()));
                                    }
                                }
                                if ui.button("收藏").clicked() {
                                    toggle_fav = Some(asset_id.clone());
                                }
                                if ui.button("下载").clicked() {
                                    if let Some(destination) = rfd::FileDialog::new().set_file_name(file_name).save_file() {
                                        save_feedback = Some(match std::fs::copy(temp_path, &destination) {
                                            Ok(_) => format!("已保存到 {}", destination.display()),
                                            Err(_) => "无法保存下载的作品。".to_owned(),
                                        });
                                    }
                                }
                                if ui.button("复制 ID").clicked() {
                                    ui.ctx().copy_text(asset_id.clone());
                                }
                                if ui.button("删除").clicked() {
                                    delete_target = Some((job_id.clone(), asset_id.clone()));
                                }
                            });
                        });
                    });
                }
            });
            ui.add_space(8.0);
            idx += cols;
        }
        if let Some((jid, aid, prm, mdl)) = edit_target {
            self.continue_editing_asset(&jid, &aid, prm, mdl);
        }
        if let Some((prm, mdl)) = regen_prompt {
            self.image_prompt = prm;
            if let Some(m) = mdl { self.image_model = m; }
        }
        if let Some(aid) = toggle_fav {
            self.queue(Section::CloudImage, "image_favorite", ApiCall::GalleryFavorite { asset_id: aid });
        }
        if let Some((jid, aid)) = delete_target {
            self.confirm_delete = Some((jid, aid));
        }
        for (label, status) in failed_downloads {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}：{status}", localized_result_label(&label))).color(ERR));
                if let Some(ids) = label.strip_prefix("asset_download:") {
                    let mut parts = ids.splitn(2, ':');
                    if let (Some(job_id), Some(asset_id)) = (parts.next(), parts.next()) {
                        let key = format!("{job_id}:{asset_id}");
                        if ui
                            .add_enabled(!self.requested_assets.contains(&key), egui::Button::new("重试"))
                            .clicked()
                        {
                            self.requested_assets.insert(key);
                            self.queue(
                                Section::CloudImage,
                                &label,
                                ApiCall::DownloadAsset {
                                    job_id: job_id.to_owned(),
                                    asset_id: asset_id.to_owned(),
                                },
                            );
                        }
                    }
                }
            });
        }
        if let Some(status) = save_feedback {
            self.save_status = status;
        }
        if !self.save_status.is_empty() {
            ui.label(RichText::new(&self.save_status).small().color(OK));
        }
    }

    fn draw_result(&self, ui: &mut egui::Ui, key: &str) {
        if let Some(result) = self.results.get(key) {
            // ★ 成功时不画状态行。
            //
            //   原来无论成败都画一行「最近作品 · UTF-8 200 · 请求 ID 9f6a421f-…」，
            //   那是**给开发者看的**：HTTP 状态码、字符集、请求 ID 对用户毫无意义，
            //   却永久占着页面底部一块地方，让整个软件看起来像调试窗口。
            //
            //   失败时才说话，而且说人话（错误文案本身已经翻译过了）。
            //   原始响应仍然可展开 —— 那是排查时真需要的东西，但默认收起。
            let failed = result.tone == ERR || result.status.contains("失败") || result.status.contains("未连接");
            if !failed {
                return;
            }
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                // 状态点 + 标题 + 状态词：比原来两个裸标签更像一个状态行
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(7.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, result.tone);
                ui.label(RichText::new(localized_result_label(key)).size(11.5).strong().color(MUTED));
                ui.label(RichText::new(&result.status).size(11.5).color(result.tone));
            });
            if let Some(body) = &result.body {
                egui::CollapsingHeader::new("Core 原始响应")
                    .id_salt(format!("response_{key}"))
                    .show(ui, |ui| {
                        // ★ 原来这里用默认 TextEdit：深色界面里它给的是白底，
                        // 一整块白会把页面质感全毁掉。改成凹槽玻璃 + 等宽浅字。
                        theme::glass_sunken().show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut redacted_json(body)).background_color(theme::GLASS_LO).text_color(TEXT)
                                    .font(egui::TextStyle::Monospace)
                                    .text_color(FAINT)
                                    .desired_rows(5)
                                    .desired_width(f32::INFINITY)
                                    .interactive(false),
                            );
                        });
                    });
            }
        }
    }

    fn draw_delete_confirm(&mut self, ctx: &egui::Context) {
        let Some((job_id, asset_id)) = self.confirm_delete.clone() else {
            return;
        };
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("delete_confirm_overlay"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (bg_rect, bg_resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(bg_rect, egui::CornerRadius::ZERO, Color32::from_rgba_unmultiplied(8, 8, 22, 165));
                let card_rect = egui::Rect::from_center_size(screen.center(), Vec2::new(360.0, 148.0));
                let mut card_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(card_rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                theme::glass_raised()
                    .fill(Color32::from_rgba_unmultiplied(28, 26, 68, 242))
                    .show(&mut card_ui, |ui| {
                        ui.label(RichText::new("确认删除作品？").size(15.0).strong().color(theme::INK));
                        ui.add_space(6.0);
                        ui.label(RichText::new("删除后作品文件将从图库与磁盘中移除，不可撤销。").size(12.0).color(theme::DIM));
                        ui.add_space(14.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::primary_button(ui, "确认删除", true, Vec2::new(96.0, 32.0)).clicked() {
                                self.queue(
                                    Section::Gallery,
                                    "gallery_delete",
                                    ApiCall::DeleteAsset { job_id: job_id.clone(), asset_id: asset_id.clone() },
                                );
                                self.generated_assets.retain(|a| a.asset_id != asset_id);
                                self.gallery_items.retain(|e| e.item.asset_id != asset_id);
                                self.gif_players.remove(&format!("{job_id}:{asset_id}"));
                                self.confirm_delete = None;
                            }
                            ui.add_space(8.0);
                            if theme::pill_button(ui, "取消", false, Vec2::new(72.0, 32.0)).clicked() {
                                self.confirm_delete = None;
                            }
                        });
                    });
                if bg_resp.clicked() && !card_rect.contains(bg_resp.interact_pointer_pos().unwrap_or_default()) {
                    self.confirm_delete = None;
                }
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.confirm_delete = None;
        }
    }

    /// 静默低频巡检 Core 最近作品：当 Antigravity / DSH 等外部宿主通过 MCP 落盘新作品时，
    /// 桌面端实时热同步并在右上角浮现「同行者新稿」星光提示。
    fn pump_live_companion_sync(&mut self) {
        if !self.core_connected || self.gallery_loading {
            return;
        }
        if self.live_sync_at.elapsed() < Duration::from_secs(6) {
            return;
        }
        self.live_sync_at = Instant::now();
        self.queue(Section::Home, "live_gallery_sync", ApiCall::GalleryRecent { limit: 8 });
    }

    /// 右上角浮现「Agent 刚递来一张新稿」轻提示胶囊，点击直达画布预览。
    fn draw_companion_toast(&mut self, ctx: &egui::Context) {
        let Some((asset_id, text, shown_at)) = self.companion_toast.clone() else {
            return;
        };
        let elapsed = shown_at.elapsed().as_secs_f32();
        if elapsed > 7.5 {
            self.companion_toast = None;
            return;
        }
        let fade_in = (elapsed / 0.25).clamp(0.0, 1.0);
        let fade_out = ((7.5 - elapsed) / 0.6).clamp(0.0, 1.0);
        let alpha = (fade_in * fade_out).clamp(0.0, 1.0);
        let screen = ctx.screen_rect();
        let w = 278.0_f32;
        let h = 42.0_f32;
        let slide_y = (1.0 - fade_in) * -10.0;
        let rect = egui::Rect::from_min_size(
            egui::pos2(screen.right() - w - 20.0, screen.top() + 56.0 + slide_y),
            Vec2::new(w, h),
        );
        egui::Area::new(egui::Id::new("companion_live_toast"))
            .fixed_pos(rect.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::click());
                let p = ui.painter();
                p.rect_filled(r, egui::CornerRadius::same(14), Color32::from_rgba_unmultiplied(28, 26, 68, (232.0 * alpha) as u8));
                p.rect_stroke(r, egui::CornerRadius::same(14), Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(185, 164, 245, (190.0 * alpha) as u8)), egui::StrokeKind::Inside);
                theme::sparkle(p, egui::pos2(r.left() + 20.0, r.center().y), 5.5, Color32::from_rgba_unmultiplied(185, 164, 245, (255.0 * alpha) as u8));
                p.text(
                    egui::pos2(r.left() + 34.0, r.center().y),
                    egui::Align2::LEFT_CENTER,
                    text,
                    egui::FontId::proportional(12.0),
                    Color32::from_rgba_unmultiplied(244, 242, 255, (255.0 * alpha) as u8),
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    if let Some(pos) = self.gallery_items.iter().position(|e| e.item.asset_id == asset_id) {
                        self.gallery_selected = pos;
                        self.queue_gallery_preview(pos);
                    }
                    self.selected = Section::CloudImage;
                    self.companion_toast = None;
                }
            });
    }

    /// Wave 4：导演分镜流水线页面。
    fn draw_storyboard(&mut self, ui: &mut egui::Ui) {
        let choices: Vec<crate::storyboard_studio::StoryboardGalleryChoice<'_>> = self
            .gallery_items
            .iter()
            .map(|entry| crate::storyboard_studio::StoryboardGalleryChoice {
                job_id: &entry.item.job_id,
                asset_id: &entry.item.asset_id,
                label: entry
                    .item
                    .prompt
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(entry.item.model.as_deref())
                    .unwrap_or("图库作品"),
                texture: entry.texture.as_ref(),
            })
            .collect();
        let actions =
            crate::storyboard_studio::draw_storyboard_studio(ui, &mut self.storyboard_studio, &choices);
        for action in actions {
            match action {
                crate::storyboard_studio::StoryboardAction::RefreshList => {
                    self.storyboard_studio.busy = true;
                    self.queue(Section::Storyboard, "storyboard_list", ApiCall::StoryboardList);
                }
                crate::storyboard_studio::StoryboardAction::CreateFromScript {
                    title,
                    script,
                    style_preset,
                    bgm_template_id,
                    target_shots,
                    width,
                    height,
                    fps,
                } => {
                    self.storyboard_studio.busy = true;
                    self.storyboard_studio.status_banner = "正在智能拆解分镜脚本…".to_owned();
                    let payload = serde_json::json!({
                        "title": title,
                        "script": script,
                        "stylePreset": style_preset,
                        "bgmTemplateId": bgm_template_id,
                        "targetShots": target_shots,
                        "width": width,
                        "height": height,
                        "fps": fps,
                    });
                    self.queue(
                        Section::Storyboard,
                        "storyboard_create",
                        ApiCall::StoryboardCreate { payload },
                    );
                }
                crate::storyboard_studio::StoryboardAction::SelectProject { id } => {
                    self.storyboard_studio.select_local(&id);
                }
                crate::storyboard_studio::StoryboardAction::SaveProject { project } => {
                    self.storyboard_studio.busy = true;
                    let id = project.id.clone();
                    let payload = serde_json::json!({
                        "title": project.title,
                        "script": project.script,
                        "stylePreset": project.style_preset,
                        "bgmTemplateId": project.bgm_template_id,
                        "shots": project.shots,
                    });
                    self.queue(
                        Section::Storyboard,
                        "storyboard_update",
                        ApiCall::StoryboardUpdate { id, payload },
                    );
                }
                crate::storyboard_studio::StoryboardAction::BindShotAsset {
                    storyboard_id,
                    shot_id,
                    job_id,
                    asset_id,
                } => {
                    self.storyboard_studio.busy = true;
                    self.queue(
                        Section::Storyboard,
                        "storyboard_bind",
                        ApiCall::StoryboardBindShot {
                            id: storyboard_id,
                            shot_id,
                            job_id,
                            asset_id,
                        },
                    );
                }
                crate::storyboard_studio::StoryboardAction::AssembleToVideo { storyboard_id } => {
                    self.storyboard_studio.busy = true;
                    self.storyboard_studio.status_banner = "正在一键装配多轨视频与原创配乐…".to_owned();
                    self.queue(
                        Section::Storyboard,
                        "storyboard_assemble",
                        ApiCall::StoryboardAssemble { id: storyboard_id },
                    );
                }
                crate::storyboard_studio::StoryboardAction::DeleteProject { storyboard_id } => {
                    self.storyboard_studio.busy = true;
                    self.queue(
                        Section::Storyboard,
                        "storyboard_delete",
                        ApiCall::StoryboardDelete { id: storyboard_id },
                    );
                }
                crate::storyboard_studio::StoryboardAction::OpenLinkedVideo { video_project_id } => {
                    self.selected_project_id = video_project_id;
                    self.go_to(Section::Video);
                }
                crate::storyboard_studio::StoryboardAction::OpenLinkedMidi { midi_project_id } => {
                    self.selected_midi_project_id = midi_project_id;
                    self.go_to(Section::Midi);
                }
            }
        }
        for idx in 0..self.gallery_items.len().min(12) {
            self.queue_gallery_thumbnail(idx);
        }
    }

    /// 第 11 工作台：灵动工坊（SoulRig Studio）60fps OpenGL 交互舞台与热加载插件平台。
    fn draw_rig_studio(&mut self, ui: &mut egui::Ui) {
        self.rig_studio
            .draw(ui, &self.api_origin, &self.audio_engine, &self.profiles);
    }

    /// Wave 4：可折叠右侧「Agent 共创实况舱」抽屉。
    fn draw_agent_drawer_panel(&mut self, ctx: &egui::Context) {
        if !self.agent_drawer.open {
            return;
        }
        let summary = self.build_agent_context_summary();
        let mut actions = Vec::new();
        egui::SidePanel::right("agent_live_drawer")
            .resizable(false)
            .exact_width(crate::agent_drawer::AGENT_DRAWER_WIDTH)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(15, 14, 40, 214))
                    .stroke(Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(212, 206, 255, 42),
                    ))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| {
                actions = crate::agent_drawer::draw_agent_drawer(ui, &mut self.agent_drawer, &summary);
            });
        for action in actions {
            match action {
                crate::agent_drawer::AgentDrawerAction::RefreshNow => {
                    self.agent_activity_last_poll = Instant::now();
                    self.queue(
                        self.selected,
                        "agent_activity",
                        ApiCall::AgentActivity {
                            limit: 50,
                            since_seq: None,
                        },
                    );
                }
                crate::agent_drawer::AgentDrawerAction::ClearHistory => {
                    self.queue(
                        self.selected,
                        "agent_activity_clear",
                        ApiCall::AgentActivityClear,
                    );
                }
                crate::agent_drawer::AgentDrawerAction::JumpToTarget {
                    target_kind,
                    target_id,
                } => match target_kind.to_ascii_lowercase().as_str() {
                    "gallery" => self.go_to(Section::Gallery),
                    "canvas" => self.go_to(Section::Canvas),
                    "video" => {
                        if let Some(id) = target_id.filter(|s| !s.is_empty()) {
                            self.selected_project_id = id;
                        }
                        self.go_to(Section::Video);
                    }
                    "midi" => {
                        if let Some(id) = target_id.filter(|s| !s.is_empty()) {
                            self.selected_midi_project_id = id;
                        }
                        self.go_to(Section::Midi);
                    }
                    "storyboard" => {
                        if let Some(id) = target_id.filter(|s| !s.is_empty()) {
                            self.storyboard_studio.select_local(&id);
                        }
                        self.go_to(Section::Storyboard);
                    }
                    "rig" | "rig_studio" | "soulrig" => self.go_to(Section::RigStudio),
                    "profile" => self.go_to(Section::Profiles),
                    _ => {}
                },
                crate::agent_drawer::AgentDrawerAction::CopyContextForAgent => {
                    let md = self.build_agent_context_markdown();
                    ctx.copy_text(md);
                    self.agent_drawer.copy_feedback = "已复制结构化上下文，可直接粘贴给 Agent".to_owned();
                }
                crate::agent_drawer::AgentDrawerAction::CloseDrawer => {
                    self.agent_drawer.set_open(false);
                }
            }
        }
    }

    fn build_agent_context_summary(&self) -> String {
        let mut lines = vec![format!("当前页面：{}", self.selected.title())];
        if !self.selected_project_id.is_empty() {
            let name = self
                .video_project_views
                .iter()
                .find(|p| p.id == self.selected_project_id)
                .map(|p| p.name.as_str())
                .unwrap_or("视频工程");
            lines.push(format!("视频工程：{name} ({})", truncate_chars(&self.selected_project_id, 12)));
        }
        if !self.selected_midi_project_id.is_empty() {
            let name = self
                .midi_projects
                .iter()
                .find(|p| p.id == self.selected_midi_project_id)
                .map(|p| p.name.as_str())
                .unwrap_or("编曲工程");
            lines.push(format!("编曲工程：{name} ({})", truncate_chars(&self.selected_midi_project_id, 12)));
        }
        if let Some(sb_id) = &self.storyboard_studio.selected_id {
            lines.push(format!("分镜工程：{}", truncate_chars(sb_id, 14)));
        }
        if let Some(rig_info) = self.rig_studio.active_project_summary_text() {
            lines.push(format!("灵动绑定：{rig_info}"));
        }
        if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
            lines.push(format!(
                "选中作品：{} · {}",
                media_type_label(&entry.item.media_type),
                truncate_chars(&entry.item.asset_id, 10)
            ));
        }
        lines.join("\n")
    }

    fn build_agent_context_markdown(&self) -> String {
        let mut out = String::from("## Creative Studio 当前创作上下文\n");
        out.push_str(&format!("- 活跃工作区：{}\n", self.selected.title()));
        out.push_str(&format!("- Core 地址：{}\n", self.api_origin));
        if !self.selected_project_id.is_empty() {
            out.push_str(&format!("- 当前视频工程 ID：`{}`\n", self.selected_project_id));
        }
        if !self.selected_midi_project_id.is_empty() {
            out.push_str(&format!("- 当前编曲工程 ID：`{}`\n", self.selected_midi_project_id));
        }
        if let Some(sb_id) = &self.storyboard_studio.selected_id {
            out.push_str(&format!("- 当前分镜工程 ID：`{sb_id}`\n"));
        }
        if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
            out.push_str(&format!(
                "- 当前图库选中：`jobId={}`, `assetId={}`\n",
                entry.item.job_id, entry.item.asset_id
            ));
        }
        out.push_str("- 可通过 MCP 工具（共 15 项）或 `/api/v1/agent/*` 直接协同创作。");
        out
    }

    fn pump_agent_activity_poll(&mut self) {
        if !self.core_connected || self.agent_drawer.paused {
            return;
        }
        let interval = if self.agent_drawer.open {
            Duration::from_secs(3)
        } else {
            Duration::from_secs(8)
        };
        if self.agent_activity_last_poll.elapsed() < interval {
            return;
        }
        self.agent_activity_last_poll = Instant::now();
        let since_seq = (self.agent_drawer.latest_seq > 0).then_some(self.agent_drawer.latest_seq);
        self.queue(
            self.selected,
            "agent_activity",
            ApiCall::AgentActivity {
                limit: 50,
                since_seq,
            },
        );
    }

    /// 判断是否存在正在推进中的后台任务（供顶栏/抽屉脉冲指示与节能调度使用）。
    fn has_active_background_tasks(&self) -> bool {
        self.jobs.values().any(|job| !is_terminal_job_state(&job.state))
            || self.video_export_job_id.is_some()
            || self.video_ai_job_id.is_some()
            || self.video_html_job_id.is_some()
            || self.video_studio.tts_busy
            || self.midi_rendering
            || self.comfy_history_in_flight
            || self.comfy_import_in_flight
            || self.model_discovering
            || self.channel_testing
            || self.rig_studio.is_busy()
    }

    /// 消费画廊搜索与灵感搜索的 ~220ms 输入防抖计时器，避免每敲一字重读 1.2MB JSON 或狂发请求。
    fn pump_search_debounces(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if let Some(due) = self.gallery_search_due {
            if now >= due {
                self.gallery_search_due = None;
                self.gallery_page_cursor = None;
                self.queue_gallery_page();
            } else {
                ctx.request_repaint_after(due.saturating_duration_since(now));
            }
        }
        if let Some(due) = self.inspiration_search_due {
            if now >= due {
                self.inspiration_search_due = None;
                let q = self.inspiration_query.clone();
                self.queue(
                    Section::PromptWorkbench,
                    "inspiration_search",
                    ApiCall::InspirationSearch {
                        q,
                        category: self.inspiration_category.clone(),
                    },
                );
            } else {
                ctx.request_repaint_after(due.saturating_duration_since(now));
            }
        }
    }

    /// Wave 2：局部涂抹重绘蒙版浮窗。
    fn draw_inpaint_mask_overlay(&mut self, ctx: &egui::Context) {
        if !self.inpaint_mask.open {
            return;
        }
        if let Some(action) = crate::inpaint_mask::draw_inpaint_modal(
            ctx,
            &mut self.inpaint_mask,
            self.inpaint_source_tex.as_ref(),
        ) {
            match action {
                crate::inpaint_mask::InpaintMaskAction::ApplyMask {
                    source_path,
                    mask_png_bytes,
                    painted_ratio,
                } => {
                    let mask_path = std::env::temp_dir()
                        .join(format!("studio-inpaint-mask-{}.png", uuid::Uuid::new_v4()));
                    match std::fs::write(&mask_path, &mask_png_bytes) {
                        Ok(()) => {
                            self.edit_files.clear();
                            if let Some(src) = source_path {
                                if src.is_file() {
                                    self.edit_files.push(src);
                                }
                            }
                            self.edit_files.push(mask_path);
                            self.image_mode = ImageMode::Edit;
                            let msg = format!(
                                "已生成局部涂抹蒙版（覆盖 {:.1}%），输入修改描述即可发起局部重绘",
                                painted_ratio * 100.0
                            );
                            self.save_status = msg.clone();
                            self.results.insert(
                                "image_edit".to_owned(),
                                ResultView { tone: OK, status: msg, body: None },
                            );
                            self.go_to(Section::CloudImage);
                        }
                        Err(err) => {
                            let msg = format!("局部涂抹蒙版保存失败（临时目录写入出错）：{err}");
                            self.save_status = msg.clone();
                            self.results.insert(
                                "image_edit".to_owned(),
                                ResultView { tone: ERR, status: msg, body: None },
                            );
                        }
                    }
                    self.inpaint_mask.open = false;
                }
                crate::inpaint_mask::InpaintMaskAction::Close => {
                    self.inpaint_mask.open = false;
                }
            }
        }
    }
}

impl eframe::App for StudioApp {
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl {
            self.rig_studio.destroy_gl(gl);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.recheck_core_if_due();
        self.repaint_first_frame_if_pending();
        self.poll_results(ctx);
        // 消费灵动工坊后台线程事件（HTTP 工程/插件/导出与砚青原声 TTS）
        self.rig_studio.poll(&self.api_origin, &self.audio_engine);
        // 消费独立视频预览解码线程已解码的 GPU 帧（不阻塞主控制面队列）
        let preview_uploaded = self.video_preview.poll(ctx);
        self.pump_live_companion_sync();
        // 画布改动防抖 600ms 后推给 Core；不放在绘制里，是因为绘制一帧可能跑好几次。
        self.pump_canvas_push();
        self.pump_search_debounces(ctx);
        self.ensure_brand_textures(ctx);
        let screen = ctx.screen_rect();
        let time = ctx.input(|i| i.time);
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.08);
        let window_focused = ctx.input(|i| i.focused);

        // 平滑 3D 视差：跟随指针柔和过渡
        let target_parallax = ctx.pointer_hover_pos().map_or(Vec2::ZERO, |p| {
            Vec2::new(
                ((p.x - screen.center().x) / (screen.width() * 0.5).max(1.0)).clamp(-1.0, 1.0),
                ((p.y - screen.center().y) / (screen.height() * 0.5).max(1.0)).clamp(-1.0, 1.0),
            )
        });
        let pk = 1.0 - (-dt * 7.0).exp();
        self.parallax += (target_parallax - self.parallax) * pk;

        // 双境平滑过渡（0.0 = 月下书房，1.0 = 玄青暗房）
        let target_darkroom = match self.darkroom_override {
            Some(true) => 1.0_f32,
            Some(false) => 0.0_f32,
            None => if self.selected == Section::Home { 0.0 } else { 1.0 },
        };
        let dk = 1.0 - (-dt * 6.5).exp();
        self.darkroom_blend += (target_darkroom - self.darkroom_blend) * dk;

        // 右侧参数抽屉平滑展开/收起插值
        let target_drawer = if self.cloud_drawer_open { 1.0_f32 } else { 0.0_f32 };
        let drk = 1.0 - (-dt * 11.0).exp();
        self.cloud_drawer_anim += (target_drawer - self.cloud_drawer_anim) * drk;

        let active_tasks = self.has_active_background_tasks();
        self.agent_drawer.has_active_tasks = active_tasks;
        let activity = if active_tasks { 1.0_f32 } else { 0.0_f32 };

        theme::paint_backdrop_living(
            &ctx.layer_painter(egui::LayerId::background()),
            screen,
            time,
            window_focused && self.selected == Section::Home,
            self.moon_hero_tex.as_ref(),
            self.darkroom_blend,
            self.parallax,
            activity,
            true,
        );
        self.draw_top_bar(ctx);
        self.draw_navigation(ctx);
        self.draw_agent_drawer_panel(ctx);
        self.draw_content(ctx);
        self.draw_inpaint_mask_overlay(ctx);
        self.draw_companion_toast(ctx);
        self.draw_delete_confirm(ctx);
        self.pump_agent_activity_poll();

        // 智能帧率调度：
        // - 播放/过渡/交互/3D展厅聚焦时 60fps 流畅驱动；
        // - 首页聚焦静置态 30fps 柔和驱动月光氛围；
        // - 切到其他页面（静止编辑）或窗口失焦时自动降频至 2Hz（500ms）彻底告别 GPU/CPU 空转！
        let preview_stats = self.video_preview.stats();
        let preview_uploading = preview_uploaded || preview_stats.pending_uploads > 0;
        let video_playing = self.selected == Section::Video
            && self.video_studio.active_tab == crate::video_studio::VideoSubTab::Timeline
            && self.video_studio.playing;
        let nav_moving = self
            .nav_last_target_rect
            .is_some_and(|r| self.nav_rail_spring.is_moving(r));
        let page_fading = self.page_transition.is_active(time)
            || self.gallery_view_transition.is_active(time)
            || self.gallery_detail_crossfade.is_active(time)
            || self.gallery_lightbox_crossfade.is_active(time);
        let home_live = window_focused && self.selected == Section::Home;
        let gallery_3d_live = window_focused && self.selected == Section::Gallery && self.gallery_3d;
        let transition_settling = window_focused
            && ((target_darkroom - self.darkroom_blend).abs() > 0.005
                || (target_drawer - self.cloud_drawer_anim).abs() > 0.005
                || (target_parallax - self.parallax).length() > 0.01);
        let audio_meter = self.audio_engine.meter();
        let audio_active = self.audio_engine.is_clip_playing()
            || audio_meter.active_voices > 0
            || audio_meter.left_rms > 0.002
            || audio_meter.right_rms > 0.002;
        let toast_active = window_focused
            && (self.companion_toast.is_some() || self.video_studio.shortcut_toast.is_some());
        let rig_live = self.selected == Section::RigStudio && self.rig_studio.has_active_document();
        let rig_high_fps = rig_live
            && (window_focused
                || self.rig_studio.is_lip_sync_playing()
                || self.rig_studio.is_interacting());

        if video_playing
            || audio_active
            || preview_uploading
            || (window_focused
                && (gallery_3d_live || page_fading || nav_moving || transition_settling || toast_active))
        {
            ctx.request_repaint();
        } else if rig_high_fps {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        } else if home_live {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        } else if rig_live {
            // 灵动工坊失焦节能：降频至 4Hz，绝不后台满载烧 GPU
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
}

fn load_ref_thumbnail(ctx: &egui::Context, path: &PathBuf) -> Option<egui::TextureHandle> {
    let bytes = std::fs::read(path).ok()?;
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().ok()?;
    let img = reader.decode().ok()?.thumbnail(192, 192).to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], img.as_raw());
    Some(ctx.load_texture(format!("ref_{}", path.display()), color, egui::TextureOptions::LINEAR))
}

fn decode_gif_player(ctx: &egui::Context, key: &str, path: &PathBuf) -> Option<GifPlayer> {
    const MAX_GIF_FRAMES: usize = 96;
    const MAX_GIF_PIXELS: usize = 32 * 1024 * 1024;
    let bytes = std::fs::read(path).ok()?;
    let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let mut frames = Vec::new();
    let mut total_pixels: usize = 0;
    for (idx, frame_res) in decoder.into_frames().enumerate() {
        if idx >= MAX_GIF_FRAMES {
            break;
        }
        let frame = frame_res.ok()?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let raw_ms = if denom == 0 { 100 } else { numer / denom };
        // 与 gif-player.tsx 保持一致：<=10ms 按 100ms 计避免 0ms 闪烁
        let delay = Duration::from_millis(u64::from(if raw_ms <= 10 { 100 } else { raw_ms }));
        let rgba = frame.into_buffer();
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        total_pixels = total_pixels.saturating_add(w.saturating_mul(h));
        if total_pixels > MAX_GIF_PIXELS {
            break;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
        let tex = ctx.load_texture(format!("gif_{key}_{idx}"), image, egui::TextureOptions::LINEAR);
        frames.push((tex, delay));
    }
    if frames.len() < 2 {
        return None;
    }
    let first_delay = frames[0].1;
    Some(GifPlayer {
        frames,
        current: 0,
        next_advance: Instant::now() + first_delay,
        playing: true,
    })
}

fn local_clock_strings() -> (String, String) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct WinSystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(st: *mut WinSystemTime);
        }
        let mut st = WinSystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        let weekday = ["Sun.", "Mon.", "Tue.", "Wed.", "Thu.", "Fri.", "Sat."]
            .get(usize::from(st.day_of_week))
            .copied()
            .unwrap_or("");
        return (
            format!("{:02}:{:02}", st.hour, st.minute),
            format!("{:04} / {:02} / {:02}   {weekday}", st.year, st.month, st.day),
        );
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let hour = (secs / 3600) % 24;
        let min = (secs / 60) % 60;
        (format!("{:02}:{:02}", hour, min), "Creative Studio".to_owned())
    }
}

impl Drop for StudioApp {
    fn drop(&mut self) {
        self.image_gen_import_json.zeroize();
        self.pairing_token.zeroize();
        self.provider_credential.zeroize();
        self.pending_credential_save = None;
        for asset in &self.generated_assets {
            let _ = std::fs::remove_file(&asset.temp_path);
        }
    }
}

fn take_core_api_pairing_token(input: &mut String) -> Option<Zeroizing<String>> {
    let token = {
        let candidate = input.trim();
        candidate
            .strip_prefix(CORE_API_TOKEN_PREFIX)
            .filter(|suffix| {
                suffix.len() == CORE_API_TOKEN_SUFFIX_LEN
                    && suffix.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .map(|_| Zeroizing::new(candidate.to_owned()))
    };
    input.zeroize();
    token
}

/// 七家服务商的预设：(键, 显示名, 默认端点, 默认模型)。
///
/// 这些默认值照 DSH 的 image-gen 配置抄的（config.d.ts），
/// 目的不是替用户决定，而是让他选中之后有个能跑的起点 —— 端点填错是最常见的卡点。
const PROVIDER_PRESETS: &[(&str, &str, &str, &str)] = &[
    ("google", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta/interactions", "gemini-3.1-flash-image"),
    ("openai", "OpenAI", "https://api.openai.com/v1", "gpt-image-2"),
    ("openai-compat", "OpenAI 兼容（中转站）", "", ""),
    ("seedream", "火山方舟 Seedream", "https://ark.cn-beijing.volces.com/api/v3", "doubao-seedream-5-0-260128"),
    ("dashscope", "通义万相 DashScope", "https://dashscope.aliyuncs.com/api/v1", "qwen-image-3.0"),
    ("xai", "xAI Grok", "https://api.x.ai/v1", "grok-imagine-image"),
    ("zhipu", "智谱 GLM", "https://open.bigmodel.cn/api/paas/v4", "glm-image"),
];

/// 生成一个没被占用的渠道 id。
///
/// 用「递增编号」而不是随机串：用户看得懂、能排序、出错时也好指认。
fn next_profile_id(existing: &[Profile]) -> String {
    let mut index = 1usize;
    loop {
        let candidate = format!("profile-{index}");
        if !existing.iter().any(|profile| profile.id == candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn provider_preset(key: &str) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    PROVIDER_PRESETS.iter().copied().find(|(k, _, _, _)| *k == key)
}

fn canonical_provider_slug(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "google" | "gemini" | "google-gemini" => Some("google"),
        "openai" => Some("openai"),
        "openai-compat" | "openai-compatible" | "openai_compat" | "compatible" | "compat" | "custom" => {
            Some("openai-compat")
        }
        "seedream" | "ark" | "doubao" | "volcengine" | "volces" => Some("seedream"),
        "dashscope" | "qwen" | "wanx" | "aliyun" => Some("dashscope"),
        "xai" | "grok" => Some("xai"),
        "zhipu" | "glm" | "bigmodel" | "cogview" => Some("zhipu"),
        _ => None,
    }
}

fn infer_provider_from_base_url(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = reqwest::Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host == "googleapis.com" || host.ends_with(".googleapis.com") {
        Some("google")
    } else if host == "api.openai.com" || host.ends_with(".openai.com") {
        Some("openai")
    } else if host == "dashscope.aliyuncs.com" || host.ends_with(".dashscope.aliyuncs.com") {
        Some("dashscope")
    } else if host == "volces.com" || host.ends_with(".volces.com") {
        Some("seedream")
    } else if host == "api.x.ai" || host.ends_with(".x.ai") || host == "x.ai" {
        Some("xai")
    } else if host == "bigmodel.cn" || host.ends_with(".bigmodel.cn") {
        Some("zhipu")
    } else {
        None
    }
}

fn provider_short_label(key: &str) -> &'static str {
    match canonical_provider_slug(key).unwrap_or("openai-compat") {
        "google" => "Google Gemini",
        "openai" => "OpenAI",
        "openai-compat" => "OpenAI 兼容",
        "seedream" => "火山方舟 Seedream",
        "dashscope" => "通义万相 DashScope",
        "xai" => "xAI Grok",
        "zhipu" => "智谱 GLM",
        _ => "OpenAI 兼容",
    }
}

fn provider_default_path_suffix(provider: &str) -> &'static str {
    match canonical_provider_slug(provider).unwrap_or("openai-compat") {
        "openai" | "openai-compat" | "xai" => "/v1",
        "dashscope" => "/api/v1",
        "seedream" => "/api/v3",
        "zhipu" => "/api/paas/v4",
        "google" => "/v1beta/interactions",
        _ => "/v1",
    }
}

fn is_loopback_host_prefix(raw: &str) -> bool {
    let authority = raw
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if authority.is_empty() {
        return false;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn normalize_profile_base_url(provider: &str, raw: &str) -> (String, Vec<String>) {
    let trimmed = raw.trim();
    let canonical = canonical_provider_slug(provider).unwrap_or("openai-compat");
    if trimmed.is_empty() {
        if let Some((_, _, endpoint, _)) = provider_preset(canonical) {
            if !endpoint.is_empty() {
                return (
                    endpoint.to_owned(),
                    vec![format!("已自动填入 {} 官方服务地址", provider_short_label(canonical))],
                );
            }
        }
        return (String::new(), Vec::new());
    }

    let mut notes = Vec::new();
    let mut candidate = trimmed.to_owned();
    let lower = candidate.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") && !candidate.contains("://") {
        if is_loopback_host_prefix(&candidate) {
            candidate = format!("http://{candidate}");
            notes.push("服务地址已补全 http://".to_owned());
        } else {
            candidate = format!("https://{candidate}");
            notes.push("服务地址已补全 https://".to_owned());
        }
    }

    let Ok(mut url) = reqwest::Url::parse(&candidate) else {
        return (candidate, notes);
    };

    const STRIP_SUFFIXES: &[&str] = &[
        "/images/generations",
        "/images/edits",
        "/chat/completions",
        "/video/generations",
        "/videos",
        "/models",
    ];
    let mut path = url.path().trim_end_matches('/').to_owned();
    let mut stripped = false;
    loop {
        let lower_path = path.to_ascii_lowercase();
        if let Some(suffix) = STRIP_SUFFIXES.iter().find(|s| lower_path.ends_with(*s)) {
            let next_len = path.len().saturating_sub(suffix.len());
            path.truncate(next_len);
            path = path.trim_end_matches('/').to_owned();
            stripped = true;
        } else {
            break;
        }
    }
    if stripped {
        notes.push("服务地址已剥离多余接口路径尾段".to_owned());
    }
    if path.is_empty() {
        let suffix = provider_default_path_suffix(canonical);
        path = suffix.to_owned();
        notes.push(format!("服务地址已补全 {suffix}"));
    }
    url.set_path(&path);
    let normalized = url.to_string().trim_end_matches('/').to_owned();
    (normalized, notes)
}

fn is_valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_valid_profile_base_url(value: &str) -> Result<(), &'static str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("缺少服务地址");
    }
    let url = reqwest::Url::parse(trimmed).map_err(|_| "服务地址格式无效或缺少 https://")?;
    let Some(host) = url.host_str() else {
        return Err("服务地址缺少主机名");
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("服务地址不能包含内嵌凭据、查询参数或片段");
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if url.scheme() == "https" || (url.scheme() == "http" && loopback) {
        Ok(())
    } else {
        Err("非本机服务地址必须使用 HTTPS")
    }
}

/// 首页状态徽章：支持只读静默徽章（`clickable = false`，绝不显示手型指针或假点击态）
/// 以及明确可跳转的实效徽章（`clickable = true`）。
fn draw_home_status_badge(
    ui: &mut egui::Ui,
    label: &str,
    tone: Color32,
    clickable: bool,
) -> egui::Response {
    let text_col = if clickable { theme::INK } else { theme::DIM };
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(theme::text::MICRO),
        text_col,
    );
    let desired = Vec2::new(galley.size().x + 24.0, 24.0);
    let sense = if clickable { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    let hovered = clickable && response.hovered();
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(12);
    let fill = if hovered {
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 54)
    } else {
        Color32::from_rgba_unmultiplied(tone.r(), tone.g(), tone.b(), 30)
    };
    let stroke_col = Color32::from_rgba_unmultiplied(
        tone.r(),
        tone.g(),
        tone.b(),
        if hovered { 188 } else { 112 },
    );
    painter.rect_filled(rect, radius, fill);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, stroke_col), egui::StrokeKind::Inside);
    painter.circle_filled(egui::pos2(rect.left() + 9.0, rect.center().y), 2.8, tone);
    painter.galley(
        egui::pos2(rect.left() + 16.0, rect.center().y - galley.size().y * 0.5),
        galley,
        text_col,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// 只要缺少核心尺寸声明（`sizes` 与 `size_table` 皆为空），即视为能力表未补全；
/// 不再因为单独勾选了 `edit_support` / `gif_support` / `supports_custom_size` 而跳过补齐。
fn is_blank_model_capabilities(cap: &api::ModelCapabilities) -> bool {
    cap.sizes.is_empty() && cap.size_table.is_empty()
}

/// 将不完整的模型能力与推荐表合并：补齐 `sizes / size_table / qualities / output_formats`，
/// 同时保留用户已显式开启的 `edit_support / gif_support / supports_custom_size / edit_format / extra_body`。
fn merge_recommended_model_capabilities(
    existing: &api::ModelCapabilities,
    provider: &str,
    model: &str,
) -> api::ModelCapabilities {
    let mut merged = recommended_model_capabilities(provider, model);
    if existing.edit_support {
        merged.edit_support = true;
    }
    if existing.gif_support {
        merged.gif_support = true;
    }
    if existing.supports_custom_size {
        merged.supports_custom_size = true;
    }
    if !existing.qualities.is_empty() {
        merged.qualities = existing.qualities.clone();
    }
    if !existing.output_formats.is_empty() {
        merged.output_formats = existing.output_formats.clone();
    }
    if existing.edit_format.is_some() {
        merged.edit_format = existing.edit_format.clone();
    }
    if existing.extra_body.is_some() {
        merged.extra_body = existing.extra_body.clone();
    }
    merged
}

fn make_size_table(
    rows: &[(&str, &[(&str, &str)])],
) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    rows.iter()
        .map(|(ratio, tiers)| {
            (
                (*ratio).to_owned(),
                tiers
                    .iter()
                    .map(|(tier, size)| ((*tier).to_owned(), (*size).to_owned()))
                    .collect(),
            )
        })
        .collect()
}

fn collect_unique_sizes(rows: &[(&str, &[(&str, &str)])]) -> Vec<String> {
    let mut out = Vec::new();
    for (_, tiers) in rows {
        for (_, size) in *tiers {
            if !out.iter().any(|existing| existing == size) {
                out.push((*size).to_owned());
            }
        }
    }
    out
}

fn seedream_is_pro_model(model: &str) -> bool {
    let trimmed = model.trim().to_ascii_lowercase();
    let trimmed = trimmed.strip_prefix("doubao-").unwrap_or(&trimmed);
    let Some(rest) = trimmed.strip_prefix("seedream-5-") else {
        return false;
    };
    rest.starts_with("0-pro")
        || rest.starts_with("0-flash")
        || rest == "5"
        || rest.starts_with("5-")
}

/// 为 7 家服务商生成与 Core `validate_size_tables` 100% 兼容的推荐模型能力表。
fn recommended_model_capabilities(provider: &str, model: &str) -> api::ModelCapabilities {
    let canonical = canonical_provider_slug(provider).unwrap_or("openai-compat");
    let model_lower = model.trim().to_ascii_lowercase();
    let str_vec = |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };

    match canonical {
        "openai" => {
            let legacy = model_lower == "dall-e-2"
                || model_lower == "dall-e-3"
                || model_lower.starts_with("gpt-image-1");
            let rows: &[(&str, &[(&str, &str)])] = if legacy {
                &[
                    ("1:1", &[("1K", "1024x1024")]),
                    ("3:2", &[("1K", "1536x1024")]),
                    ("2:3", &[("1K", "1024x1536")]),
                ]
            } else {
                &[
                    ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
                    ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
                    ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
                    ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
                    ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
                    ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152"), ("4K", "3840x2160")]),
                    ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048"), ("4K", "2160x3840")]),
                ]
            };
            let mut qualities = str_vec(&["auto", "low", "medium", "high"]);
            if model_lower.starts_with("gpt-image-2.6-sunburst")
                || model_lower.starts_with("gpt-image-2.6-flare")
            {
                qualities.push("ultra".to_owned());
            } else if model_lower.starts_with("gpt-image-2.5-sunburst")
                || model_lower.starts_with("gpt-image-2.5-flare")
            {
                qualities.push("xhigh".to_owned());
                qualities.push("max".to_owned());
                qualities.push("ultra".to_owned());
            }
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: true,
                qualities,
                output_formats: str_vec(&["png", "jpeg", "webp", "gif"]),
                gif_support: true,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        "google" => {
            let rows: &[(&str, &[(&str, &str)])] = &[
                ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048"), ("4K", "4096x4096")]),
                ("3:2", &[("1K", "1248x832"), ("2K", "2496x1664"), ("4K", "4992x3328")]),
                ("2:3", &[("1K", "832x1248"), ("2K", "1664x2496"), ("4K", "3328x4992")]),
                ("4:3", &[("1K", "1184x864"), ("2K", "2368x1728"), ("4K", "4736x3456")]),
                ("3:4", &[("1K", "864x1184"), ("2K", "1728x2368"), ("4K", "3456x4736")]),
                ("4:5", &[("1K", "896x1152"), ("2K", "1792x2304"), ("4K", "3584x4608")]),
                ("5:4", &[("1K", "1152x896"), ("2K", "2304x1792"), ("4K", "4608x3584")]),
                ("16:9", &[("1K", "1344x768"), ("2K", "2688x1536"), ("4K", "5376x3072")]),
                ("9:16", &[("1K", "768x1344"), ("2K", "1536x2688"), ("4K", "3072x5376")]),
                ("21:9", &[("1K", "1536x672"), ("2K", "3072x1344"), ("4K", "6144x2688")]),
            ];
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: false,
                qualities: str_vec(&["1K", "2K", "4K"]),
                output_formats: str_vec(&["png", "jpeg", "webp"]),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        "seedream" => {
            let (rows, qualities): (&[(&str, &[(&str, &str)])], &[&str]) = if seedream_is_pro_model(&model_lower) {
                (
                    &[
                        ("1:1", &[("1K", "1024x1024"), ("1.5K", "1536x1536"), ("2K", "2048x2048")]),
                        ("4:3", &[("1K", "1152x864"), ("1.5K", "1792x1344"), ("2K", "2368x1776")]),
                        ("3:4", &[("1K", "864x1152"), ("1.5K", "1344x1792"), ("2K", "1776x2368")]),
                        ("16:9", &[("1K", "1424x800"), ("1.5K", "2048x1152"), ("2K", "2816x1584")]),
                        ("9:16", &[("1K", "800x1424"), ("1.5K", "1152x2048"), ("2K", "1584x2816")]),
                        ("3:2", &[("1K", "1248x832"), ("1.5K", "1872x1248"), ("2K", "2496x1664")]),
                        ("2:3", &[("1K", "832x1248"), ("1.5K", "1248x1872"), ("2K", "1664x2496")]),
                        ("21:9", &[("1K", "1568x672"), ("1.5K", "2352x1008"), ("2K", "3136x1344")]),
                    ],
                    &["1K", "1.5K", "2K"],
                )
            } else {
                (
                    &[
                        ("1:1", &[("2K", "2048x2048"), ("3K", "3072x3072"), ("4K", "4096x4096")]),
                        ("4:3", &[("2K", "2304x1728"), ("3K", "3456x2592"), ("4K", "4704x3520")]),
                        ("3:4", &[("2K", "1728x2304"), ("3K", "2592x3456"), ("4K", "3520x4704")]),
                        ("16:9", &[("2K", "2848x1600"), ("3K", "4096x2304"), ("4K", "5504x3040")]),
                        ("9:16", &[("2K", "1600x2848"), ("3K", "2304x4096"), ("4K", "3040x5504")]),
                        ("3:2", &[("2K", "2496x1664"), ("3K", "3744x2496"), ("4K", "4992x3328")]),
                        ("2:3", &[("2K", "1664x2496"), ("3K", "2496x3744"), ("4K", "3328x4992")]),
                        ("21:9", &[("2K", "3136x1344"), ("3K", "4704x2016"), ("4K", "6240x2656")]),
                    ],
                    &["2K", "3K", "4K"],
                )
            };
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: false,
                qualities: str_vec(qualities),
                output_formats: str_vec(&["png", "jpeg"]),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        "dashscope" => {
            let rows: &[(&str, &[(&str, &str)])] = &[
                ("1:1", &[("512", "512x512"), ("1K", "1024x1024"), ("2K", "2048x2048")]),
                ("3:2", &[("512", "768x512"), ("1K", "1536x1024"), ("2K", "2046x1364")]),
                ("2:3", &[("512", "512x768"), ("1K", "1024x1536"), ("2K", "1364x2046")]),
                ("4:3", &[("512", "640x480"), ("1K", "1152x864"), ("2K", "2048x1536")]),
                ("3:4", &[("512", "480x640"), ("1K", "864x1152"), ("2K", "1536x2048")]),
                ("16:9", &[("512", "720x405"), ("1K", "1664x928"), ("2K", "2048x1152")]),
                ("9:16", &[("512", "405x720"), ("1K", "928x1664"), ("2K", "1152x2048")]),
            ];
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: false,
                qualities: str_vec(&["512", "1K", "2K"]),
                output_formats: str_vec(&["png"]),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        "xai" => {
            let rows: &[(&str, &[(&str, &str)])] = &[
                ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
                ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
                ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
                ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
                ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
                ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152")]),
                ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048")]),
                ("21:9", &[("1K", "1568x672"), ("2K", "3136x1344")]),
            ];
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: false,
                qualities: str_vec(&["1K", "2K"]),
                output_formats: str_vec(&["png", "jpeg"]),
                gif_support: false,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
        "zhipu" => {
            let rows: &[(&str, &[(&str, &str)])] = &[
                ("1:1", &[("hd", "1280x1280")]),
                ("3:2", &[("hd", "1568x1056")]),
                ("2:3", &[("hd", "1056x1568")]),
                ("4:3", &[("hd", "1472x1088")]),
                ("3:4", &[("hd", "1088x1472")]),
                ("16:9", &[("hd", "1728x960")]),
                ("9:16", &[("hd", "960x1728")]),
            ];
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: false,
                qualities: str_vec(&["hd"]),
                output_formats: str_vec(&["png"]),
                gif_support: false,
                edit_support: false,
                edit_format: None,
                extra_body: None,
            }
        }
        // openai-compat：通用模型 qualities 留空，避免在 Core 本地误杀中转站自定义清晰度档位；
        // 对 gpt-image-2.6 / 2.5 的 sunburst / flare 系列补全 16:9 / 9:16 的 4K 档位及完整质量白名单（含 ultra）。
        _ => {
            let is_sunburst_26 = model_lower.starts_with("gpt-image-2.6-sunburst")
                || model_lower.starts_with("gpt-image-2.6-flare");
            let is_sunburst_25 = model_lower.starts_with("gpt-image-2.5-sunburst")
                || model_lower.starts_with("gpt-image-2.5-flare");
            let is_sunburst_family = is_sunburst_26 || is_sunburst_25;
            let rows: &[(&str, &[(&str, &str)])] = if is_sunburst_family {
                &[
                    ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
                    ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
                    ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
                    ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
                    ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
                    ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152"), ("4K", "3840x2160")]),
                    ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048"), ("4K", "2160x3840")]),
                ]
            } else {
                &[
                    ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
                    ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
                    ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
                    ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
                    ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
                    ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152")]),
                    ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048")]),
                ]
            };
            let qualities = if is_sunburst_26 {
                str_vec(&["auto", "low", "medium", "high", "ultra"])
            } else if is_sunburst_25 {
                str_vec(&["auto", "low", "medium", "high", "xhigh", "max", "ultra"])
            } else {
                Vec::new()
            };
            api::ModelCapabilities {
                sizes: collect_unique_sizes(rows),
                size_table: make_size_table(rows),
                supports_custom_size: true,
                qualities,
                output_formats: str_vec(&["png", "jpeg", "webp", "gif"]),
                gif_support: true,
                edit_support: true,
                edit_format: None,
                extra_body: None,
            }
        }
    }
}

fn resolved_model_capabilities(profile: &Profile, model: &str) -> api::ModelCapabilities {
    match profile.models.get(model) {
        Some(cap) if !is_blank_model_capabilities(cap) => cap.clone(),
        Some(cap) => merge_recommended_model_capabilities(cap, &profile.provider, model),
        None => recommended_model_capabilities(&profile.provider, model),
    }
}

/// 纯函数版渠道自动完善器：返回 `(变更说明列表, 需要刷新编辑器缓存的模型名列表)`。
fn auto_complete_profile(draft: &mut Profile, existing: &[Profile]) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let mut refreshed_models = Vec::new();

    // 1. Trim 所有基础字段
    draft.id = draft.id.trim().to_owned();
    draft.label = draft.label.trim().to_owned();
    let provider_raw = draft.provider.trim().to_owned();
    let base_url_raw = draft.base_url.trim().to_owned();
    draft.model = draft.model.trim().to_owned();
    draft.text_model = draft
        .text_model
        .take()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if draft.id.is_empty() {
        draft.id = next_profile_id(existing);
        notes.push(format!("已自动分配渠道 ID「{}」", draft.id));
    }

    // 清理模型表 key 前后空白
    let trimmed_models: std::collections::BTreeMap<String, api::ModelCapabilities> =
        std::mem::take(&mut draft.models)
            .into_iter()
            .filter_map(|(k, v)| {
                let key = k.trim().to_owned();
                (!key.is_empty()).then_some((key, v))
            })
            .collect();
    draft.models = trimmed_models;

    // 2. 服务商自动识别（别名 + 域名推断 + 默认回落 openai-compat）
    let canonical_from_field = canonical_provider_slug(&provider_raw);
    let inferred_from_url = infer_provider_from_base_url(&base_url_raw);
    let resolved_provider = match canonical_from_field {
        Some(slug) if slug != "openai-compat" => {
            if provider_raw != slug {
                notes.push(format!("已将服务商规范化为 {}", provider_short_label(slug)));
            }
            slug
        }
        Some("openai-compat") => {
            if let Some(inferred) = inferred_from_url {
                notes.push(format!("已按域名自动识别为 {}", provider_short_label(inferred)));
                inferred
            } else {
                if provider_raw != "openai-compat" {
                    notes.push("已将服务商规范化为 OpenAI 兼容".to_owned());
                }
                "openai-compat"
            }
        }
        _ => {
            if let Some(inferred) = inferred_from_url {
                notes.push(format!("已按域名自动识别为 {}", provider_short_label(inferred)));
                inferred
            } else {
                notes.push("已自动识别为 OpenAI 兼容".to_owned());
                "openai-compat"
            }
        }
    };
    draft.provider = resolved_provider.to_owned();

    // 3. 服务地址智能规范化
    let (normalized_url, url_notes) = normalize_profile_base_url(&draft.provider, &base_url_raw);
    draft.base_url = normalized_url;
    notes.extend(url_notes);

    // 4. 默认模型自动补齐
    if draft.model.is_empty() {
        if let Some(first_model) = draft.models.keys().next().cloned() {
            draft.model = first_model.clone();
            notes.push(format!("已将模型 {first_model} 设为默认图片模型"));
        } else if draft.provider != "openai-compat" {
            if let Some((_, _, _, preset_model)) = provider_preset(&draft.provider) {
                if !preset_model.is_empty() {
                    draft.model = preset_model.to_owned();
                    notes.push(format!("已自动填入默认图片模型 {preset_model}"));
                }
            }
        }
    }

    // 5. 名称自动补齐
    if draft.label.is_empty() {
        let short = provider_short_label(&draft.provider);
        let host = reqwest::Url::parse(&draft.base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .filter(|h| !h.is_empty());
        draft.label = match host {
            Some(host) => format!("{short} · {host}"),
            None => short.to_owned(),
        };
        notes.push(format!("已自动生成渠道名称「{}」", draft.label));
    }

    // 6. 默认模型同步进模型表 & 填充空白能力行
    if !draft.model.is_empty() && !draft.models.contains_key(&draft.model) {
        let cap = recommended_model_capabilities(&draft.provider, &draft.model);
        let ratio_count = cap.size_table.len();
        draft.models.insert(draft.model.clone(), cap);
        refreshed_models.push(draft.model.clone());
        notes.push(format!(
            "已为模型 {} 自动填充 {} 组比例与编辑能力",
            draft.model, ratio_count
        ));
    }

    let provider_for_models = draft.provider.clone();
    let mut filled_blank_count = 0usize;
    for (model_id, cap) in draft.models.iter_mut() {
        if is_blank_model_capabilities(cap) {
            *cap = merge_recommended_model_capabilities(cap, &provider_for_models, model_id);
            if !refreshed_models.contains(model_id) {
                refreshed_models.push(model_id.clone());
            }
            filled_blank_count += 1;
        }
    }
    if filled_blank_count > 0 {
        notes.push(format!("已为 {filled_blank_count} 个空白模型自动填充比例与编辑能力"));
    }

    (notes, refreshed_models)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileReadiness {
    all_ready: bool,
    headline: String,
    provider_ok: bool,
    provider_note: String,
    base_url_ok: bool,
    base_url_note: String,
    model_ok: bool,
    model_note: String,
    credential_saved: bool,
    credential_pending: bool,
    credential_note: String,
}

fn evaluate_profile_readiness(
    draft: &Profile,
    profiles: &[Profile],
    pending_key_nonempty: bool,
) -> ProfileReadiness {
    let provider_slug = canonical_provider_slug(&draft.provider);
    let provider_ok = provider_slug.is_some();
    let provider_note = match provider_slug {
        Some(slug) => format!("服务商：{}", provider_short_label(slug)),
        None => "服务商未识别".to_owned(),
    };

    let base_url_check = is_valid_profile_base_url(&draft.base_url);
    let base_url_ok = base_url_check.is_ok();
    let base_url_note = match base_url_check {
        Ok(()) => "服务地址有效".to_owned(),
        Err(reason) => reason.to_owned(),
    };

    let model_trimmed = draft.model.trim();
    let (model_ok, model_note) = if model_trimmed.is_empty() {
        (false, "缺少默认图片模型".to_owned())
    } else if draft
        .models
        .get(model_trimmed)
        .is_some_and(|cap| !is_blank_model_capabilities(cap))
    {
        (true, "模型与能力表就绪".to_owned())
    } else {
        (false, "模型能力表待补全".to_owned())
    };

    let saved_in_core = profiles
        .iter()
        .any(|p| p.id == draft.id.trim() && p.credential_configured.is_some());
    let credential_saved = draft.credential_configured == Some(true);
    let credential_pending = !credential_saved && pending_key_nonempty;
    let credential_note = if credential_saved {
        "密钥已写入 Core".to_owned()
    } else if credential_pending {
        "密钥已填入，待保存写入".to_owned()
    } else {
        "未配置服务商密钥".to_owned()
    };

    let all_ready = provider_ok && base_url_ok && model_ok && credential_saved && saved_in_core;
    let headline = if all_ready {
        "✅ 渠道配置完整，已可在「云端生图」与「AI 视频」中使用".to_owned()
    } else {
        let mut missing = Vec::new();
        if !provider_ok {
            missing.push("服务商");
        }
        if !base_url_ok {
            missing.push("服务地址");
        }
        if model_trimmed.is_empty() {
            missing.push("默认图片模型");
        } else if !model_ok {
            missing.push("模型能力表");
        }
        if !credential_saved && !credential_pending {
            missing.push("服务商密钥");
        }
        if !missing.is_empty() {
            format!("渠道尚未就绪 · 尚缺：{}（可点「自动完善配置」一键补齐）", missing.join("、"))
        } else if credential_pending {
            "参数与密钥已就绪 · 点击下方「保存渠道并写入密钥」即刻生效".to_owned()
        } else {
            "草稿尚未写入 Core · 点击下方「保存渠道信息」后即可使用".to_owned()
        }
    };

    ProfileReadiness {
        all_ready,
        headline,
        provider_ok,
        provider_note,
        base_url_ok,
        base_url_note,
        model_ok,
        model_note,
        credential_saved,
        credential_pending,
        credential_note,
    }
}

fn provider_display_name(key: &str) -> String {
    let canonical = canonical_provider_slug(key).unwrap_or(key);
    PROVIDER_PRESETS
        .iter()
        .find(|(k, _, _, _)| *k == canonical)
        .map(|(_, label, _, _)| (*label).to_owned())
        .unwrap_or_else(|| {
            if key.is_empty() {
                "选择服务商".to_owned()
            } else {
                format!("{key}（未知）")
            }
        })
}

fn valid_comfy_prompt_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn is_terminal_job_state(state: &str) -> bool {
    matches!(state.to_ascii_lowercase().as_str(), "succeeded" | "completed" | "failed" | "cancelled")
}

fn is_gpt_image_2(profile: &Profile, model: &str) -> bool {
    let provider = profile.provider.to_ascii_lowercase();
    let model = model.to_ascii_lowercase();
    provider.contains("openai") && (model == "gpt-image-2" || model.starts_with("gpt-image-2."))
}

fn sorted_ratios(
    table: &std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
) -> Vec<String> {
    const RATIO_ORDER: &[&str] = &[
        "auto", "1:1", "3:2", "2:3", "4:3", "3:4", "4:5", "5:4", "16:9", "9:16", "21:9",
    ];
    let mut ratios: Vec<String> = table.keys().cloned().collect();
    let rank = |ratio: &str| {
        RATIO_ORDER
            .iter()
            .position(|known| *known == ratio)
            .unwrap_or(RATIO_ORDER.len())
    };
    ratios.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    ratios
}

fn effective_size_table(
    profile: &Profile,
    model: &str,
    caps: &api::ModelCapabilities,
) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    if !caps.size_table.is_empty() {
        return caps.size_table.clone();
    }
    if is_gpt_image_2(profile, model) {
        return make_size_table(&[
            ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
            ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
            ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
            ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
            ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
            ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152"), ("4K", "3840x2160")]),
            ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048"), ("4K", "2160x3840")]),
        ]);
    }
    if caps.sizes.is_empty() || is_blank_model_capabilities(caps) {
        return recommended_model_capabilities(&profile.provider, model).size_table;
    }
    Default::default()
}

fn provider_default_quality(profile: &Profile, model: &str) -> Option<String> {
    is_gpt_image_2(profile, model).then(|| "auto".to_owned())
}

fn provider_default_format(profile: &Profile, model: &str) -> Option<String> {
    is_gpt_image_2(profile, model).then(|| "png".to_owned())
}

fn load_system_cjk_fonts(ctx: &egui::Context) -> String {
    let windows = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let candidates = [
        ("Microsoft YaHei", "msyh.ttc"),
        ("SimHei", "simhei.ttf"),
        ("SimSun", "simsun.ttc"),
        ("DengXian", "Deng.ttf"),
        ("Yu Gothic", "YuGothR.ttc"),
        ("Meiryo", "meiryo.ttc"),
    ];
    let mut definitions = egui::FontDefinitions::default();
    let mut loaded = Vec::new();
    for (label, file) in candidates {
        let path = windows.join("Fonts").join(file);
        if let Ok(bytes) = std::fs::read(path) {
            let name = format!("studio-cjk-{}", loaded.len());
            definitions.font_data.insert(name.clone(), egui::FontData::from_owned(bytes).into());
            loaded.push((name, label));
        }
    }
    if loaded.is_empty() {
        return "未找到本机 CJK 字体；继续使用 eframe 默认字库，部分中文字符可能无法显示。".to_owned();
    }
    for family_name in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(family) = definitions.families.get_mut(&family_name) {
            for (font_name, _) in loaded.iter().rev() {
                family.insert(0, font_name.clone());
            }
        }
    }
    let labels = loaded.iter().map(|(_, label)| *label).collect::<Vec<_>>().join("、");
    ctx.set_fonts(definitions);
    format!("已加载系统中文字体：{labels}")
}

/// 三栏工作台共用的栏头：左标题、右可选状态，下方一条分隔线。
///
/// 取自 dsh-image-gen 工作台：左右栏各有一个固定高度的标题栏，三栏顶边对齐，
/// 但彼此不相通（没有全局顶部条）。统一走这里，页面才不会各写各的。
fn rail_header(ui: &mut egui::Ui, title: &str, trailing: Option<&str>) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 26.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(RichText::new(title).size(13.0).strong().color(TEXT));
            if let Some(trailing) = trailing {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(trailing).size(11.0).color(FAINT));
                });
            }
        },
    );
    ui.separator();
}

fn apply_theme(ctx: &egui::Context) {
    // 强制锁死 Dark 主题：防止 Windows 浅色系统设置让标准按钮/标签退化成浅灰底+黑字。
    ctx.options_mut(|options| options.theme_preference = egui::ThemePreference::Dark);
    ctx.set_theme(egui::Theme::Dark);
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.visuals.dark_mode = true;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = Color32::from_rgb(22, 20, 56);
    style.visuals.faint_bg_color = Color32::from_rgb(30, 28, 70);
    style.visuals.extreme_bg_color = Color32::from_rgb(20, 18, 50);
    style.visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(28, 26, 66);
    style.visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(28, 26, 66);
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(76, 72, 130));
    // 输入框、下拉框与标准按钮统一为透亮深靛玻璃，绝不出现浅灰块与黑字。
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 32, 76);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(44, 41, 94);
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(98, 92, 162));
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(60, 56, 118);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(68, 63, 130);
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(165, 154, 240));
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, theme::INK);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(86, 78, 156);
    style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(92, 84, 164);
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, theme::ACCENT);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    style.visuals.widgets.open.bg_fill = Color32::from_rgb(56, 52, 112);
    style.visuals.widgets.open.weak_bg_fill = Color32::from_rgb(56, 52, 112);
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, theme::LAVENDER);
    style.visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, theme::INK);
    style.visuals.selection.bg_fill = Color32::from_rgb(112, 96, 204);
    style.visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
    style.visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(138, 128, 210));
    style.visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.open.corner_radius = egui::CornerRadius::same(8);
    style.visuals.text_cursor.stroke = Stroke::new(1.5_f32, theme::LAVENDER);
    style.spacing.text_edit_width = 200.0;
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style(style);
}

/// ★ 把 Core 给的 `message` 一起带出来。
///
/// 2026-12-01 实测踩到：保存渠道缺 `model` 时，Core 明明回了
/// `"profile label and model are required"` —— 一句话说清缺什么。
/// 但界面只显示「请求参数无效」，因为 `friendly_error_code` 只吃 code、
/// 把 message 整个丢掉了。用户看到的是一句正确但无用的话。
///
/// 规则：**后端给了具体说明就用它**（它比我们猜得准），
/// 只在后端没给时才退回那张中文对照表。
fn friendly_error_detail(code: &str, message: Option<&str>) -> String {
    match message.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => format!("{text}"),
        None => friendly_error_code(code),
    }
}

fn friendly_error_code(code: &str) -> String {
    match code {
        "service_unavailable" => "Core 未连接、请求超时或连接被拒绝".to_owned(),
        "credential_unconfigured" => "尚未配置 Core 配对码".to_owned(),
        "invalid_origin" => "API 地址无效；仅允许本机回环地址".to_owned(),
        "invalid_request" => "请求参数无效".to_owned(),
        "input_unavailable" => "无法读取所选本地文件".to_owned(),
        "asset_too_large" | "thumbnail_too_large" => "文件超过桌面端大小限制".to_owned(),
        "thumbnail_dimensions" => "缩略图尺寸超过安全上限".to_owned(),
        "thumbnail_decode" => "缩略图格式无效或无法解码".to_owned(),
        "asset_save" => "无法另存作品".to_owned(),
        "invalid_response" => "Core 返回的数据格式无效".to_owned(),
        "not_found" => "Core 未找到请求的资源".to_owned(),
        "unauthorized" => "Core 配对码无效或权限不足".to_owned(),
        "forbidden" => "Core 拒绝访问此资源".to_owned(),
        other => format!("Core 返回错误（{other}）"),
    }
}

fn friendly_api_error(error: &ApiError) -> String {
    let request_id = error.request_id.as_deref().map(|id| format!(" · 请求 ID：{id}")).unwrap_or_default();
    format!(
        "{}（错误码：{}{request_id}）",
        friendly_error_detail(&error.code, Some(error.message.as_str())),
        error.code
    )
}

fn job_state_label(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "accepted" | "queued" => "排队中".to_owned(),
        "running" => "处理中".to_owned(),
        "succeeded" | "completed" => "已完成".to_owned(),
        "failed" => "失败".to_owned(),
        "cancelled" => "已取消".to_owned(),
        other => format!("状态：{other}"),
    }
}

fn response_status(reply: &ApiReply) -> (Color32, String) {
    let body = &reply.body;
    let code = body.pointer("/error/code").and_then(Value::as_str);
    if reply.http_status >= 400 || code.is_some() {
        let reason = code.map(friendly_error_code).unwrap_or_else(|| "请求被 Core 拒绝".to_owned());
        let request_id = reply.request_id.as_deref()
            .or_else(|| body.pointer("/error/requestId").and_then(Value::as_str))
            .or_else(|| body.get("requestId").and_then(Value::as_str))
            .map(|id| format!(" · 请求 ID：{id}"))
            .unwrap_or_default();
        let error_code = code.unwrap_or("http_error");
        return (ERR, format!("请求失败（HTTP {}）：{reason}（错误码：{error_code}{request_id}）", reply.http_status));
    }
    let status = body
        .pointer("/data/state")
        .or_else(|| body.pointer("/data/status"))
        .or_else(|| body.get("status"))
        .and_then(Value::as_str);
    match status {
        Some("accepted" | "queued") => (WARN, format!("HTTP {} · 任务已排队", reply.http_status)),
        Some("running") => (WARN, format!("HTTP {} · 任务处理中", reply.http_status)),
        Some("succeeded" | "completed") => (OK, format!("HTTP {} · 已完成", reply.http_status)),
        Some("failed") => (ERR, format!("HTTP {} · 任务失败", reply.http_status)),
        Some("cancelled") => (ERR, format!("HTTP {} · 任务已取消", reply.http_status)),
        Some(other) => (MUTED, format!("HTTP {} · Core 状态：{other}", reply.http_status)),
        None => (WARN, format!("HTTP {} · 已收到响应，完成状态未知", reply.http_status)),
    }
}

/// 解析图库分页响应。信封里 data 必须有 items 数组，否则判为无效。
/// 按字符数截断（中文按字算，不按字节），超出补省略号。
/// 尝试启动与 GUI 同目录的 `studio-server.exe`。
///
/// 为什么由 GUI 来做：Core 是本地服务，GUI 是它唯一的客户端。让用户去双击一个
/// 脚本，等于把「本地服务怎么起」这个实现细节推给他 —— 而他只想要能出图。
///
/// 返回新进程的 pid（仅用于显示），失败时返回可读的原因。
///
/// 注意：**不等待它就绪**。拉起之后由既有的 health 轮询去发现它上线；
/// 在这里阻塞会让界面卡住，那比连不上更糟。
fn spawn_local_core() -> Result<u32, String> {
    // 只在开发/便携布局里这么干：可执行文件旁边就得有 studio-server.exe。
    let exe = std::env::current_exe().map_err(|error| format!("读不到自身路径：{error}"))?;
    let Some(directory) = exe.parent() else {
        return Err("可执行文件没有父目录".into());
    };
    let server = directory.join(if cfg!(windows) { "studio-server.exe" } else { "studio-server" });
    if !server.is_file() {
        return Err(format!(
            "同目录下没有 studio-server（{}）。若已单独部署 Core，请用「连接设置」填地址",
            server.display()
        ));
    }
    let mut command = std::process::Command::new(&server);
    command.current_dir(directory);
    if let Some(home) = std::env::var_os("CREATIVE_STUDIO_HOME") {
        if !home.is_empty() {
            command.env("CREATIVE_STUDIO_HOME", home);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // 把输出留给自己，别污染 GUI 的 stdout；失败原因仍能从 spawn 错误里拿到。
    command.stdout(std::process::Stdio::null());
    command.stderr(std::process::Stdio::null());
    let child = command.spawn().map_err(|error| format!("启动失败：{error}"))?;
    Ok(child.id())
}

fn truncate_chars(text: &str, limit: usize) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, ch) in text.chars().enumerate() {
        if index >= limit {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

/// 测试入口：把中间省略暴露给 tests.rs（它在另一个模块里）。
#[cfg(test)]
pub(crate) fn truncate_middle_for_test(text: &str, limit: usize) -> String {
    truncate_middle(text, limit)
}

/// 中间省略：保住头尾，只吃掉中间那一段。
///
/// ★ 为什么卡片标题要用它：图库里同一批图的提示词往往长得很像
///   （`test image image-09f67d00…` 与 `test image image-3ab2d70d…`），
///   **区别恰恰在尾部**。从尾部截断会让四张卡片看起来一模一样，
///   用户没法分辨哪张是哪张 —— 截图里就是这个样子。
fn truncate_middle(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_owned();
    }
    // 头部略多于尾部：开头通常是「这是什么类型」，尾部是「哪一张」。
    let head = limit * 3 / 5;
    let tail = limit.saturating_sub(head + 1);
    let mut out = String::with_capacity(text.len());
    for ch in chars.iter().take(head) {
        out.push(*ch);
    }
    out.push('…');
    for ch in chars.iter().skip(chars.len() - tail) {
        out.push(*ch);
    }
    out
}

fn decode_gallery_page(body: &Value) -> Option<api::GalleryPage> {
    let data = body.get("data")?;
    let items = data.get("items")?.as_array()?;
    let parsed: Option<Vec<api::GalleryItem>> = items
        .iter()
        .map(|item| serde_json::from_value::<api::GalleryItem>(item.clone()).ok())
        .collect();
    let parsed = parsed?;
    let next_cursor = data.get("nextCursor").and_then(|value| value.as_str()).map(str::to_owned);
    let total = data.get("total").and_then(|value| value.as_u64()).unwrap_or(parsed.len() as u64) as usize;
    Some(api::GalleryPage { items: parsed, next_cursor, total })
}

fn decode_gallery_items(body: &Value) -> Option<Vec<GalleryItem>> {
    let data = body.get("data").unwrap_or(body);
    let rows = data.get("items").and_then(Value::as_array)?;
    let items = rows.iter().map(|row| {
        let item = serde_json::from_value::<GalleryItem>(row.clone()).ok()?;
        let valid_ids = uuid::Uuid::parse_str(&item.job_id).is_ok() && uuid::Uuid::parse_str(&item.asset_id).is_ok();
        let visual = item.media_type.starts_with("image/") || item.media_type.starts_with("video/");
        (valid_ids && visual).then_some(item)
    }).collect::<Option<Vec<_>>>()?;
    Some(items)
}

/// 解析灵感库响应。
///
/// 两种形状都要认：`/inspiration` 返回目录（sources[0].cases），
/// `/inspiration/search` 返回 hits 数组。前者用于首次加载，后者用于搜索。
fn decode_inspiration(body: &Value) -> Option<(Vec<InspirationCase>, Vec<String>)> {
    let data = body.get("data").unwrap_or(body);
    // 目录形状
    if let Some(source) = data.get("sources").and_then(Value::as_array).and_then(|s| s.first()) {
        let cases = source
            .get("cases")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(parse_inspiration_case).collect())
            .unwrap_or_default();
        let categories = source
            .get("categories")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        return Some((cases, categories));
    }
    // 搜索形状：hits 只带少量字段，分类沿用上一次的。
    if let Some(rows) = data.get("hits").and_then(Value::as_array) {
        let cases = rows.iter().filter_map(parse_inspiration_case).collect();
        return Some((cases, Vec::new()));
    }
    None
}

fn parse_inspiration_case(row: &Value) -> Option<InspirationCase> {
    let get = |key: &str| row.get(key).and_then(Value::as_str);
    let id = get("id")?.to_owned();
    let title = get("title").unwrap_or_default().to_owned();
    let prompt = get("prompt").unwrap_or_default().to_owned();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    Some(InspirationCase {
        id,
        title,
        prompt,
        category: get("category").unwrap_or_default().to_owned(),
        styles: row
            .get("styles")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default(),
    })
}

/// 灵感库里的一条案例（只保留界面要用的字段）。
#[derive(Clone, Debug, Default)]
struct InspirationCase {
    id: String,
    title: String,
    prompt: String,
    category: String,
    styles: Vec<String>,
}

/// 所有节点围成的世界坐标矩形；空画布时返回 None。
fn canvas_content_rect(doc: &crate::canvas::CanvasDoc) -> Option<egui::Rect> {
    let mut iter = doc.items.iter();
    let first = iter.next()?.rect();
    Some(iter.fold(first, |acc, item| acc.union(item.rect())))
}

/// 把纹理贴到任意四边形（三维投影后的四个角）。
///
/// `q` 的顺序固定为 左上、右上、左下、右下（屏幕坐标）。
/// UV 也按这个顺序写：左上/右上取 v=0，左下/右下取 v=1。
///
/// ★ 这个顺序不能想当然：投影为了把「世界 y 向上」翻成「屏幕 y 向下」取过负号，
///   而纹理 v 是「0 在上」。两者各自都对，合起来就会上下颠倒 ——
///   第一版三维图库整面墙的图都是倒的，就是这个原因。
fn quad_mesh(texture: egui::TextureId, q: [egui::Pos2; 4]) -> egui::Mesh {
    quad_mesh_tinted(texture, q, Color32::WHITE)
}

fn quad_mesh_tinted(texture: egui::TextureId, q: [egui::Pos2; 4], tint: Color32) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    mesh.texture_id = texture;
    let uvs = [
        egui::pos2(0.0, 0.0),
        egui::pos2(1.0, 0.0),
        egui::pos2(0.0, 1.0),
        egui::pos2(1.0, 1.0),
    ];
    for (corner, uv) in q.iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex { pos: *corner, uv, color: tint });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh
}

/// 三维镜面地面倒影网格：上沿取原图底边（v=1.0）带微亮反光，下沿淡出到全透明。
fn quad_mesh_reflection(texture: egui::TextureId, q: [egui::Pos2; 4], top_alpha: u8) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    mesh.texture_id = texture;
    let top_col = Color32::from_rgba_unmultiplied(185, 195, 255, top_alpha);
    let bot_col = Color32::from_rgba_unmultiplied(140, 150, 230, 0);
    let verts = [
        (q[0], egui::pos2(0.0, 1.0), top_col),
        (q[1], egui::pos2(1.0, 1.0), top_col),
        (q[2], egui::pos2(0.0, 0.35), bot_col),
        (q[3], egui::pos2(1.0, 0.35), bot_col),
    ];
    for (pos, uv, color) in verts {
        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh
}

fn quad_mesh_solid(q: [egui::Pos2; 4], color: Color32) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    for corner in q {
        mesh.colored_vertex(corner, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh
}

fn media_type_label(media_type: &str) -> &'static str {
    let media_type = media_type.to_ascii_lowercase();
    if media_type == "image/gif" { "GIF 动图" }
    else if media_type.starts_with("image/") { "图片作品" }
    else if media_type.starts_with("video/") { "视频作品" }
    else { "其他作品" }
}

/// 将 "16:9" / "3:4" 之类的比例字面量拆成浮点宽高，用于绘制微型比例画框图标。
fn parse_ratio_dims(ratio: &str) -> (f32, f32) {
    let mut parts = ratio.split(':');
    let w = parts.next().and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(1.0);
    let h = parts.next().and_then(|s| s.trim().parse::<f32>().ok()).unwrap_or(1.0);
    (w.max(0.25), h.max(0.25))
}

/// 在提示词中点击切换一段词韵芯片（已存在则移出并整理多余分隔符，不存在则以中文逗号追加）。
fn toggle_prompt_chip(prompt: &mut String, chip: &str) {
    if prompt.contains(chip) {
        let cleaned = prompt
            .replace(&format!("，{chip}"), "")
            .replace(&format!("{chip}，"), "")
            .replace(&format!(", {chip}"), "")
            .replace(&format!("{chip}, "), "")
            .replace(chip, "");
        *prompt = cleaned.trim().trim_matches('，').trim_matches(',').trim().to_owned();
    } else if prompt.trim().is_empty() {
        *prompt = chip.to_owned();
    } else {
        let trimmed = prompt.trim_end().trim_end_matches('，').trim_end_matches(',');
        *prompt = format!("{trimmed}，{chip}");
    }
}

fn media_extension(media_type: &str) -> &'static str {
    match media_type.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => "bin",
    }
}

fn gallery_created_at(value: &Value) -> String {
    let Some(value) = value.as_str().map(str::trim).filter(|value| !value.is_empty()) else {
        return "时间未知".to_owned();
    };
    let normalized = value.replace('T', " " );
    normalized.chars().take(16).collect()
}

fn short_id(value: &str) -> String {
    value.chars().take(8).collect()
}

fn open_asset_with_system(path: &PathBuf) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn().map(|_| ())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(path).spawn().map(|_| ())
    }
}

fn localized_result_label(key: &str) -> String {
    let base = if let Some(ids) = key.strip_prefix("asset_download:") {
        format!("作品下载（{}）", ids.split(':').next().unwrap_or_default())
    } else if key.starts_with("asset_save:") {
        "作品另存".to_owned()
    } else if key.starts_with("gallery_thumbnail:") {
        "作品缩略图".to_owned()
    } else if key.starts_with("job_status:") {
        "任务状态".to_owned()
    } else {
        match key {
            "health" => "Core 状态",
            "capabilities" => "模型能力",
            "profiles" => "渠道列表",
            "profile_save" => "渠道信息保存",
            "provider_credential_save" => "服务商密钥保存",
            "provider_credential_clear" => "服务商密钥清除",
            "image_generate" => "图片生成",
            "image_edit" => "图片编辑",
            "prompt_catalog" => "提示词库",
            "prompt_import" => "提示词导入",
            "prompt_parse" => "标签解析",
            "prompt_compile" => "提示词编译",
            "prompt_expand" => "提示词扩写",
            "comfy_status" => "本地丹房状态",
            "comfy_action" => "本地丹房操作",
            "comfy_generate" => "本地生成",
            "comfy_history" => "ComfyUI 任务历史",
            "comfy_import" => "导入到作品库",
            "video_projects" => "视频项目",
            "video_hardware" => "视频编码硬件",
            "video_presets" => "导演风格包",
            "video_create" => "新建视频项目",
            "video_upload" => "视频导入",
            "video_clip_attach" => "添加视频片段",
            "video_edit" => "时间线编辑",
            "video_undo" => "撤回视频编辑",
            "video_redo" => "恢复视频编辑",
            "video_export" => "视频导出",
            "midi_templates" => "编曲模板",
            "midi_projects" => "编曲工程",
            "midi_create" => "新建编曲",
            "midi_save" => "保存编曲",
            "midi_edit" => "编曲编辑",
            "midi_undo" => "撤回编曲",
            "midi_redo" => "恢复编曲",
            "midi_delete" => "删除编曲",
            "midi_render_wav" => "合成音频试听",
            "midi_send_to_video" => "配乐送入视频",
            "midi_export_mid" => "导出 MIDI 文件",
            "midi_import_mid" => "导入 MIDI 文件",
            "gallery_recent" => "最近作品",
            _ => "Core 任务",
        }.to_owned()
    };
    base
}

fn parse_image_gen_profile(input: &str) -> Result<(Profile, bool), &'static str> {
    use std::collections::BTreeMap;

    const PROFILE_ID: &str = "image-gen-openai-compat";
    const INVALID_PREVIEW: &str = "请粘贴成功的预览 JSON，仅接受工具返回的安全配置字段。";

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Preview {
        profile_id: String,
        profile_update: Update,
        source_credential_configured: bool,
        imported: bool,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Envelope {
        ok: Option<bool>,
        status: Option<String>,
        #[serde(default)]
        request_id: String,
        #[serde(default)]
        job_id: String,
        #[serde(default)]
        error: EmptyError,
        data: Preview,
    }

    #[derive(Default, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EmptyError {}

    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Import {
        Direct(Preview),
        Wrapped(Envelope),
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Update {
        label: String,
        provider: String,
        base_url: String,
        model: String,
        models: BTreeMap<String, Capability>,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Capability {
        size_table: BTreeMap<String, BTreeMap<String, String>>,
        edit_support: bool,
        edit_format: String,
    }

    if input.len() > 256 * 1024 {
        return Err("渠道配置 JSON 超出大小限制。");
    }
    let preview = match serde_json::from_str::<Import>(input) {
        Ok(Import::Direct(preview)) => preview,
        Ok(Import::Wrapped(result))
            if result.ok != Some(false)
                && result.status.as_deref().is_none_or(|status| status == "succeeded")
                && result.request_id.is_empty()
                && result.job_id.is_empty() => {
            let _ = result.error;
            result.data
        }
        _ => return Err(INVALID_PREVIEW),
    };
    if preview.imported || preview.profile_id != PROFILE_ID {
        return Err(INVALID_PREVIEW);
    }
    let id = preview.profile_id;
    let update = preview.profile_update;
    if update.provider != "openai-compat" {
        return Err("只支持导入 openai-compat 渠道。");
    }
    if update.label.trim().is_empty() || update.label.len() > 256 || update.label.chars().any(char::is_control)
        || !image_gen_safe_identifier(&update.model, 256, b"._:/@-") {
        return Err("渠道名称或模型名格式无效。");
    }
    let base_url = parse_image_gen_profile_url(&update.base_url)
        .ok_or("服务地址须为 HTTPS 或 HTTP 回环地址，且不能包含凭据、查询或片段。")?;
    if update.models.len() != 1 || !update.models.contains_key(&update.model) {
        return Err("模型配置须与预览中的默认模型一致。");
    }
    let mut models = BTreeMap::new();
    for (name, capability) in update.models {
        if !image_gen_safe_identifier(&name, 256, b"._:/@-")
            || !valid_image_gen_size_table(&capability.size_table)
            || !matches!(capability.edit_format.as_str(), "multipart" | "jsonImageUrlArray" | "formReferenceImages")
        {
            return Err("模型能力包含无效的模型名、尺寸表或编辑格式。");
        }
        models.insert(name, api::ModelCapabilities {
            size_table: capability.size_table,
            edit_support: capability.edit_support,
            edit_format: Some(capability.edit_format),
            ..Default::default()
        });
    }
    Ok((Profile {
        id,
        label: update.label,
        provider: update.provider,
        base_url,
        model: update.model,
        models,
        ..Default::default()
    }, preview.source_credential_configured))
}

fn image_gen_safe_identifier(value: &str, max_len: usize, punctuation: &[u8]) -> bool {
    value.len() <= max_len
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || punctuation.contains(&b))
        && !value.split('/').any(image_gen_key_prefix)
}

fn image_gen_key_prefix(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    ["sk-", "aiza", "ghp_", "github_pat_", "xai-"].iter().any(|prefix| lower.starts_with(*prefix))
}

fn parse_image_gen_profile_url(value: &str) -> Option<String> {
    if value.len() > 2048 || value.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '!' | '\\' | '%')) {
        return None;
    }
    let (_, rest) = value.split_once("://")?;
    let authority = rest.split('/').next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let url = reqwest::Url::parse(value).ok()?;
    let host = url.host_str()?;
    let host_name = host.trim_end_matches('.').to_ascii_lowercase();
    let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok();
    let loopback = host == "localhost" || host.ends_with(".localhost")
        || ip.is_some_and(|address| address.is_loopback());
    if !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
        || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || ip.is_some_and(image_gen_private_address)
        || (!loopback && ip.is_none()
            && (!host_name.contains('.') || host_name.ends_with(".local")
                || host_name.ends_with(".internal") || host_name.ends_with(".localhost")))
        || url.path().bytes().any(|b| !b.is_ascii_alphanumeric() && !b"/._~-".contains(&b))
        || rest.split('/').skip(1).any(image_gen_key_prefix) {
        return None;
    }
    Some(url.to_string())
}

fn image_gen_private_address(address: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match address {
        IpAddr::V4(ip) => {
            let [first, second, _, _] = ip.octets();
            ip.is_private() || ip.is_link_local() || ip.is_multicast()
                || first == 0 || first >= 240 || (first == 100 && (64..=127).contains(&second))
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return mapped.is_loopback() || image_gen_private_address(IpAddr::V4(mapped));
            }
            ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_unspecified() || ip.is_multicast()
        }
    }
}

fn valid_image_gen_size_table(table: &std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>) -> bool {
    fn digits(value: &str, max: usize) -> bool {
        !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_digit())
    }
    fn dimension(value: &str) -> Option<u32> {
        (digits(value, 4) && !value.starts_with('0')).then(|| value.parse().ok()).flatten()
    }
    table.len() <= 64 && table.iter().all(|(ratio, tiers)| {
        ratio.split_once(':').is_some_and(|(w, h)| digits(w, 8) && digits(h, 8))
            && !tiers.is_empty() && tiers.len() <= 32
            && tiers.iter().all(|(tier, size)| {
                image_gen_safe_identifier(tier, 64, b"._-")
                    && !["token", "secret", "password", "credential", "apikey", "api_key", "authorization", "cookie"]
                        .iter().any(|word| tier.to_ascii_lowercase().contains(*word))
                    && size.split_once('x').and_then(|(w, h)| Some((dimension(w)?, dimension(h)?)))
                        .is_some_and(|(w, h)| w <= 8192 && h <= 8192 && w * h <= 33_554_432)
            })
    })
}

fn decode_profiles(body: &Value) -> Option<Vec<Profile>> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("profiles").and_then(Value::as_array))?;
    serde_json::from_value(Value::Array(rows.clone())).ok()
}

fn project_rows(body: &Value) -> Vec<(String, String)> {
    let data = body.get("data").unwrap_or(body);
    let Some(rows) = data
        .as_array()
        .or_else(|| data.get("projects").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row
                .get("id")
                .or_else(|| row.get("projectId"))?
                .as_str()?
                .to_owned();
            let name = row
                .get("name")
                .or_else(|| row.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            Some((id, name))
        })
        .collect()
}

#[derive(Clone)]
struct TimelineClip {
    name: String,
    start_ms: u64,
    end_ms: u64,
}

fn selected_project_clips(body: &Value, selected: &str) -> Vec<TimelineClip> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("projects").and_then(Value::as_array));
    let Some(project) = rows.and_then(|items| {
        items.iter().find(|item| {
            item.get("id")
                .or_else(|| item.get("projectId"))
                .and_then(Value::as_str)
                == Some(selected)
        })
    }) else {
        return Vec::new();
    };
    let Some(clips) = project.get("clips").and_then(Value::as_array) else {
        return Vec::new();
    };
    clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            let start = clip
                .get("startMs")
                .or_else(|| clip.get("inMs"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let end = clip
                .get("endMs")
                .or_else(|| clip.get("outMs"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    clip.get("durationMs")
                        .and_then(Value::as_u64)
                        .map(|d| start.saturating_add(d))
                })
                .unwrap_or(start.saturating_add(1000));
            TimelineClip {
                name: clip
                    .get("name")
                    .or_else(|| clip.get("id"))
                    .or_else(|| clip.get("clipId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("片段 {}", index + 1)),
                start_ms: start,
                end_ms: end,
            }
        })
        .collect()
}

fn nonempty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// 纯 Rust 零依赖标准 Base64 解码器（供 MIDI WAV 试听等回包解析使用）。
fn decode_base64_standard(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn redacted_json(value: &Value) -> String {
    fn redact(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| {
                        let normalized: String = key
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric())
                            .flat_map(char::to_lowercase)
                            .collect();
                        let sensitive = normalized == "token"
                            || normalized.ends_with("token")
                            || normalized.contains("apikey")
                            || normalized == "authorization"
                            || normalized == "password"
                            || normalized.ends_with("password")
                            || normalized == "cookie"
                            || normalized.ends_with("cookie")
                            || normalized.contains("privatekey")
                            || normalized == "secret"
                            || normalized.ends_with("secret")
                            || normalized == "credentialvalue"
                            || normalized == "providerkey";
                        (
                            key.clone(),
                            if sensitive {
                                Value::String("[redacted]".to_owned())
                            } else {
                                redact(value)
                            },
                        )
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
            _ => value.clone(),
        }
    }
    serde_json::to_string_pretty(&redact(value)).unwrap_or_else(|_| "{}".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_gen_preview_fixture() -> Value {
        serde_json::json!({
            "profileId": "image-gen-openai-compat",
            "profileUpdate": {
                "label": "DSH Image Gen · OpenAI-compatible",
                "provider": "openai-compat",
                "baseUrl": "https://relay.example/v1",
                "model": "vendor/gpt-image-2",
                "models": {"vendor/gpt-image-2": {
                    "sizeTable": {"1:1": {"1K": "1024x1024"}},
                    "editSupport": true,
                    "editFormat": "jsonImageUrlArray"
                }}
            },
            "sourceCredentialConfigured": true,
            "imported": false
        })
    }

    #[test]
    fn image_gen_import_preserves_tool_projection() {
        let direct = image_gen_preview_fixture();
        let wrapped = serde_json::json!({"ok":true,"status":"succeeded","requestId":"","jobId":"","error":{},"data":direct.clone()});
        for input in [direct.clone(), wrapped, serde_json::json!({"data": direct})] {
            let (draft, source) = parse_image_gen_profile(&input.to_string()).unwrap();
            assert!(source);
            assert_eq!(draft.credential_configured, None);
            assert_eq!(draft.id, "image-gen-openai-compat");
            assert_eq!(draft.base_url, "https://relay.example/v1");
            assert_eq!(draft.model, "vendor/gpt-image-2");
            let model = &draft.models[&draft.model];
            assert_eq!(model.size_table["1:1"]["1K"], "1024x1024");
            assert_eq!(model.edit_format.as_deref(), Some("jsonImageUrlArray"));
            assert!(model.edit_support);
        }
    }

    #[test]
    fn image_gen_import_rejects_untrusted_metadata() {
        let fixture = image_gen_preview_fixture();
        for url in ["http://relay.example/v1", "https://user:placeholder@relay.example/v1", "https://192.168.1.1/v1", "https://[fd00::1]/v1", "https://[::ffff:10.0.0.1]/v1", "https://169.254.169.254/v1", "https://relay.internal/v1", "https://relay.example/v1?key=value", "https://relay.example/sk-placeholder/v1", "https://relay.example/%73k-placeholder"] {
            let mut input = fixture.clone();
            input["profileUpdate"]["baseUrl"] = Value::String(url.to_owned());
            assert!(parse_image_gen_profile(&input.to_string()).is_err());
        }
        for value in [
            serde_json::json!({"provider":"openai"}),
            serde_json::json!({"model":"  "}),
            // EXAMPLE 前缀：这是「必须被拒绝的合成字段」，不该长得像真凭据
            // （打包脚本的凭据扫描会拦像密钥的字符串）。
            serde_json::json!({"apiKey":"EXAMPLE-synthetic-field"}),
            serde_json::json!({"models":{"model":{"extraBody":{"authorization":"EXAMPLE-synthetic-field"}}}}),
            serde_json::json!({"models":{"model":{"sizeTable":{"1:1":{"1K":"8192x8192"}}}}}),
        ] {
            let mut input = fixture.clone();
            input["profileUpdate"].as_object_mut().unwrap().extend(value.as_object().unwrap().clone());
            assert!(parse_image_gen_profile(&input.to_string()).is_err());
        }
        let mut input = fixture;
        input["profileUpdate"]["baseUrl"] = serde_json::json!("http://127.0.0.1:8080/v1");
        input["sourceCredentialConfigured"] = serde_json::json!(false);
        assert!(!parse_image_gen_profile(&input.to_string()).unwrap().1);
    }

    #[test]
    fn image_gen_import_rejects_unknown_fields_without_echoing_values() {
        let mut input = image_gen_preview_fixture();
        let marker = "fixture-private-marker";
        for field in ["apiKey", "headers"] {
            input["profileUpdate"][field] = serde_json::json!(marker);
            let message = parse_image_gen_profile(&input.to_string()).unwrap_err();
            assert!(!message.contains(marker));
            input["profileUpdate"].as_object_mut().unwrap().remove(field);
        }
        input["profileId"] = serde_json::json!("other-profile");
        assert!(parse_image_gen_profile(&input.to_string()).is_err());
        input["profileId"] = serde_json::json!("image-gen-openai-compat");
        input["imported"] = serde_json::json!(true);
        assert!(parse_image_gen_profile(&input.to_string()).is_err());
    }

    #[test]
    fn gallery_parser_distinguishes_empty_results_from_invalid_envelopes() {
        assert!(decode_gallery_items(&serde_json::json!({"data":{"items":[]}})).is_some_and(|items| items.is_empty()));
        assert!(decode_gallery_items(&serde_json::json!({"data":{}})).is_none());
        assert!(decode_gallery_items(&serde_json::json!({"data":{"items":[{}]}})).is_none());
    }

    #[test]
    fn launcher_port_selects_a_loopback_api_origin_and_rejects_invalid_values() {
        assert_eq!(api_origin_for_port(Some("49120")), "http://127.0.0.1:49120");
        assert_eq!(api_origin_for_port(Some("0")), DEFAULT_ORIGIN);
        assert_eq!(api_origin_for_port(Some("not-a-port")), DEFAULT_ORIGIN);
        assert_eq!(api_origin_for_port(None), DEFAULT_ORIGIN);
    }

    #[test]
    fn pairing_handoff_only_accepts_generated_api_tokens_and_clears_input() {
        let expected = "studio_0123456789abcdef0123456789abcdef";
        let mut api_token = expected.to_owned();
        let copied = take_core_api_pairing_token(&mut api_token).unwrap();
        assert_eq!(copied.as_str(), expected);
        assert!(api_token.is_empty());

        for mut rejected in [
            "studio-admin_0123456789abcdef0123456789abcdef".to_owned(),
            "provider-secret".to_owned(),
            "studio_0123456789abcdef".to_owned(),
        ] {
            assert!(take_core_api_pairing_token(&mut rejected).is_none());
            assert!(rejected.is_empty());
        }
    }

    #[test]
    fn terminal_states_stop_automatic_job_polling() {
        assert!(!is_terminal_job_state("queued"));
        assert!(!is_terminal_job_state("running"));
        assert!(is_terminal_job_state("succeeded"));
        assert!(is_terminal_job_state("failed"));
        assert!(is_terminal_job_state("cancelled"));
    }

    #[test]
    fn gpt_image_two_defaults_resolve_ratio_to_literal_pixels() {
        // ★ 必须给 id —— 这正是一条被「只跑 studio-core」掩盖了很久的回归。
        //
        //   我给 effective_size_table 加了一条「没配渠道时给通用档位」的兜底分支，
        //   判据是 `profile.id.is_empty()`。而 Profile::default() 的 id 恰好是空串，
        //   于是这个测试走进了兜底分支，拿到的 tier 叫 "1K" 而不是 "standard"。
        //
        //   回归一直存在，只是 desktop crate 的测试从来没被跑过 ——
        //   runtest.cmd 写的是 `-p studio-core --lib`。
        let profile = Profile {
            id: "test-profile".into(),
            provider: "openai-compatible".into(),
            ..Profile::default()
        };
        let table = effective_size_table(&profile, "gpt-image-2.1", &api::ModelCapabilities::default());
        assert_eq!(table["1:1"]["1K"], "1024x1024");
        assert_eq!(table["3:2"]["1K"], "1536x1024");
        assert_eq!(table["16:9"]["4K"], "3840x2160");
        assert_eq!(table["9:16"]["4K"], "2160x3840");
        assert_eq!(provider_default_quality(&profile, "gpt-image-2.1").as_deref(), Some("auto"));
        assert_eq!(provider_default_format(&profile, "gpt-image-2.1").as_deref(), Some("png"));
    }

    #[test]
    fn response_status_renders_receipt_state_from_data() {
        let reply = ApiReply {
            http_status: 202,
            body: serde_json::json!({"status":"succeeded","data":{"jobId":"job-1","state":"running","artifacts":[]}}),
            request_id: None,
            downloaded_asset: None,
            thumbnail_preview: None,
        };
        let (tone, status) = response_status(&reply);
        assert_eq!(tone, WARN);
        assert!(status.contains("任务处理中"));
    }

    #[test]
    fn user_visible_copy_stays_simplified_and_errors_keep_diagnostics() {
        let source = include_str!("app.rs");
        for traditional in [
            ["視", "頻"].concat(),
            ["提示", "詞"].concat(),
            ["雲", "端"].concat(),
            ["無", "法"].concat(),
            ["項", "目"].concat(),
        ] {
            assert!(!source.contains(&traditional), "traditional UI text remains: {traditional}");
        }
        for english in [
            ["GIF ", "output"].concat(),
            ["Check ", "history"].concat(),
            ["Upload & ", "attach clip"].concat(),
            ["Video ", "files"].concat(),
            ["JSON ", "capabilities"].concat(),
            ["No project ", "loaded"].concat(),
            ["No video ", "selected"].concat(),
            ["provider ", "default"].concat(),
        ] {
            assert!(!source.contains(&english), "English UI text remains: {english}");
        }
                // ★ 这条原来断言的是 `start-studio.cmd` —— 而打包产出里根本没有这个文件，
        //   只有 `run-studio-server.cmd` 与 `start-studio.ps1`。
        //   于是提示让用户去双击一个不存在的东西：照做必然失败，且看不出为什么。
        //   测试当初把这个错名字锁住了，等于替错误背书。
        assert!(source.contains("run-studio-server.cmd"));
        // 只扫**用户可见的那句话**，不扫整份源码 —— 注释里要能写「原来错成什么」.
        // 否则这条断言会连解释一起禁掉，下一个人就看不出这里曾经错过。
        let hint = source
            .lines()
            .find(|line| line.contains("Core 尚未连接"))
            .expect("连接提示应当还在");
        assert!(!hint.contains("start-studio.cmd"), "别再提示一个不存在的文件：{hint}");

        let error = ApiError {
            code: "service_unavailable".to_owned(),
            message: "Core 请求超时。".to_owned(),
            request_id: Some("req-42".to_owned()),
        };
        let label = friendly_api_error(&error);
        assert!(label.contains("错误码：service_unavailable"));
        assert!(label.contains("请求 ID：req-42"));

        let reply = ApiReply {
            http_status: 503,
            body: serde_json::json!({"error": {"code": "service_unavailable"}}),
            request_id: Some("req-503".to_owned()),
            downloaded_asset: None,
            thumbnail_preview: None,
        };
        let (_, label) = response_status(&reply);
        assert!(label.contains("请求失败"));
        assert!(label.contains("错误码：service_unavailable"));
        assert!(label.contains("请求 ID：req-503"));
    }

    fn test_studio_app() -> (StudioApp, mpsc::Receiver<WorkItem>) {
        let credentials = Arc::new(VolatileCredentialStore::new());
        let preview_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let rig_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let has_gl = false;
        let (work_tx, work_rx) = mpsc::channel::<WorkItem>();
        let (_result_tx, result_rx) = mpsc::channel::<WorkResult>();
        let app = StudioApp {
            selected: Section::Profiles,
            api_origin: DEFAULT_ORIGIN.to_owned(),
            auto_spawn_attempted: false,
            core_recheck_at: None,
            core_recheck_left: 0,
            core_connected: true,
            brand_logo: None,
            brand_hero: None,
            moon_hero_tex: None,
            moon_avatar_tex: None,
            moon_empty_tex: None,
            pending_first_paint: false,
            pairing_token: String::new(),
            pairing_feedback: None,
            credentials,
            provider_credential: String::new(),
            pending_credential_save: None,
            sync_draft_on_profiles_refresh: false,
            last_saved_profile_id: None,
            work_tx,
            result_rx,
            results: HashMap::new(),
            core_state: "Core 已就绪".to_owned(),
            core_tone: OK,
            core_data_dir: None,
            core_version: None,
            font_status: String::new(),
            backdrop: theme::Backdrop::default(),
            show_connection: false,
            profiles: Vec::new(),
            selected_profile_id: String::new(),
            profile_draft: Profile {
                id: "profile-1".to_owned(),
                provider: "openai-compat".to_owned(),
                ..Profile::default()
            },
            image_gen_import_json: String::new(),
            image_gen_import_error: None,
            image_gen_import_source: None,
            new_model_id: String::new(),
            model_sizes: HashMap::new(),
            model_qualities: HashMap::new(),
            model_formats: HashMap::new(),
            model_size_tables: HashMap::new(),
            model_extra_bodies: HashMap::new(),
            invalid_model_json: HashSet::new(),
            image_mode: ImageMode::Generate,
            image_model: String::new(),
            image_prompt: String::new(),
            image_size: String::new(),
            image_ratio: String::new(),
            image_tier: String::new(),
            use_custom_size: false,
            custom_width: 1024,
            custom_height: 1024,
            image_quality: String::new(),
            image_format: String::new(),
            gif_mode: false,
            gif_frames: 9,
            gif_duration: 200,
            edit_files: Vec::new(),
            prompt_folder: None,
            prompt_text: String::new(),
            prompt_show_nsfw: false,
            compile_formats: [true; 5],
            include_negative: true,
            expand_nsfw: false,
            comfy_prompt: String::new(),
            comfy_params: DanfangForm::default(),
            comfy_adjustments: Vec::new(),
            comfy_workflow_choice: ComfyWorkflowChoice::CoreSelected,
            comfy_custom_workflow: String::new(),
            comfy_prompt_id: String::new(),
            comfy_history_in_flight: false,
            comfy_history_next_poll: None,
            comfy_history_polls_left: 0,
            comfy_import_in_flight: false,
            comfy_import_job_id: None,
            video_projects: Value::Null,
            video_file: None,
            selected_project_id: String::new(),
            new_project_name: String::new(),
            clip_id: String::new(),
            trim_start_ms: 0,
            trim_end_ms: 5000,
            split_at_ms: 2500,
            reorder_index: 0,
            timeline_zoom: 1.0,
            export_format: "mp4".to_owned(),
            jobs: HashMap::new(),
            requested_assets: HashSet::new(),
            generated_assets: Vec::new(),
            gallery_items: Vec::new(),
            gallery_selected: 0,
            gallery_checked: Default::default(),
            gallery_loading: false,
            gallery_thumbnail_requested: HashSet::new(),
            gallery_preview_requested: HashSet::new(),
            gallery_retry: Vec::new(),
            image_count: 1,
            gallery_query: String::new(),
            gallery_search_due: None,
            gallery_media: String::new(),
            gallery_favorite_only: false,
            gallery_model_filter: None,
            gallery_model_facets: Vec::new(),
            inspiration_cases: Vec::new(),
            inspiration_categories: Vec::new(),
            inspiration_query: String::new(),
            inspiration_search_due: None,
            inspiration_category: None,
            inspiration_loaded: false,
            preview_zoom: 1.0,
            preview_pan: egui::Vec2::ZERO,
            gallery_fullscreen: false,
            compare_mode: false,
            compare_targets: Vec::new(),
            canvas_doc: crate::canvas::CanvasDoc::default(),
            canvas_view: crate::canvas::Viewport::default(),
            canvas_sequence: 0,
            canvas_push_due: None,
            canvas_textures: HashMap::new(),
            canvas_texture_requested: HashSet::new(),
            canvas_digest: String::new(),
            model_discovering: false,
            gallery_carousel: crate::gallery3d::Carousel::default(),
            gallery_3d: false,
            gallery_detail_crossfade: crate::motion::CrossfadeImageTransition::new(),
            gallery_lightbox_crossfade: crate::motion::CrossfadeImageTransition::new(),
            gallery_view_transition: crate::motion::ViewModeTransition::new(),
            discovered_models: Vec::new(),
            gallery_next_cursor: None,
            gallery_page_cursor: None,
            gallery_total: 0,
            gallery_open_after_download: HashSet::new(),
            gallery_edit_after_download: HashSet::new(),
            gallery_save_targets: HashMap::new(),
            ref_thumbnails: HashMap::new(),
            gif_players: HashMap::new(),
            confirm_delete: None,
            save_status: String::new(),
            darkroom_blend: 1.0,
            darkroom_override: None,
            parallax: Vec2::ZERO,
            gallery_3d_hover: None,
            cloud_drawer_open: true,
            cloud_drawer_anim: 1.0,
            split_compare: false,
            split_ratio: 0.5,
            split_secondary: None,
            cloud_star_drawer: false,
            live_sync_at: Instant::now(),
            known_latest_asset: None,
            companion_toast: None,
            design_board: crate::design_board::DesignBoardState::default(),
            canvas_dirty: false,
            canvas_force_pull: false,
            nav_rail_spring: crate::motion::NavRailSpring::new(),
            nav_last_target_rect: None,
            page_transition: crate::motion::PageTransition::new(),
            last_rendered_section: Section::Profiles,
            gallery_retry_attempts: HashMap::new(),
            gallery_failed_keys: HashSet::new(),
            video_studio: crate::video_studio::VideoStudioState::default(),
            video_project_views: Vec::new(),
            html_templates: Vec::new(),
            video_monitor_tex: None,
            video_preview: crate::video_preview::VideoPreviewEngine::new(preview_credentials),
            video_hw_label: None,
            video_hw_accelerated: false,
            director_presets: Vec::new(),
            video_export_enabled: false,
            video_ffmpeg_available: None,
            video_export_job_id: None,
            video_ai_job_id: None,
            video_html_job_id: None,
            video_pending_audio_project: None,
            video_status_banner: String::new(),
            audio_engine: crate::audio_engine::NativeAudioEngine::new(),
            midi_studio: crate::midi_studio::MidiStudioState::default(),
            midi_projects: Vec::new(),
            midi_templates: Vec::new(),
            selected_midi_project_id: String::new(),
            midi_rendering: false,
            midi_pending_play: None,
            midi_cached_audio_fingerprint: None,
            midi_status_banner: String::new(),
            midi_beat_markers_by_video: HashMap::new(),
            channel_test_result: None,
            channel_testing: false,
            gallery_3d_magnifier: false,
            inpaint_mask: crate::inpaint_mask::InpaintMaskState::default(),
            inpaint_source_tex: None,
            inpaint_pending_gallery_key: None,
            design_board_send_to_video: false,
            video_audio_loaded_media_id: None,
            video_audio_loading_media_id: None,
            video_audio_was_playing: false,
            video_srt_export_target: None,
            video_pip_textures: HashMap::new(),
            storyboard_studio: crate::storyboard_studio::StoryboardStudioState::default(),
            agent_drawer: {
                let mut d = crate::agent_drawer::AgentDrawerState::default();
                if std::env::var("CREATIVE_STUDIO_AGENT_DRAWER").is_ok_and(|v| v == "1") {
                    d.open = true;
                }
                d
            },
            agent_activity_last_poll: Instant::now() - std::time::Duration::from_secs(10),
            rig_studio: crate::rig_studio::RigStudioState::new(has_gl, rig_credentials),
        };
        (app, work_rx)
    }

    #[test]
    fn auto_complete_normalizes_url_protocol_suffix_and_trailing_endpoints() {
        let cases = [
            ("openai-compat", "api.example.com", "https://api.example.com/v1"),
            ("openai-compat", "localhost:8080", "http://localhost:8080/v1"),
            ("openai-compat", "127.0.0.1:9000/", "http://127.0.0.1:9000/v1"),
            ("openai-compat", "[::1]:8080", "http://[::1]:8080/v1"),
            (
                "openai-compat",
                "https://relay.example.com/v1/images/generations/",
                "https://relay.example.com/v1",
            ),
            (
                "openai-compat",
                "https://relay.example.com/v1/images/edits",
                "https://relay.example.com/v1",
            ),
            (
                "openai-compat",
                "https://relay.example.com/v1/chat/completions",
                "https://relay.example.com/v1",
            ),
            (
                "openai-compat",
                "https://relay.example.com/v1/models",
                "https://relay.example.com/v1",
            ),
            (
                "openai-compat",
                "https://relay.example.com/v1/video/generations",
                "https://relay.example.com/v1",
            ),
            (
                "openai-compat",
                "https://relay.example.com/v1/videos/",
                "https://relay.example.com/v1",
            ),
            ("dashscope", "https://dashscope.aliyuncs.com", "https://dashscope.aliyuncs.com/api/v1"),
            ("seedream", "https://ark.cn-beijing.volces.com", "https://ark.cn-beijing.volces.com/api/v3"),
            ("zhipu", "https://open.bigmodel.cn", "https://open.bigmodel.cn/api/paas/v4"),
            (
                "google",
                "https://generativelanguage.googleapis.com",
                "https://generativelanguage.googleapis.com/v1beta/interactions",
            ),
        ];
        for (provider, input, expected) in cases {
            let (normalized, _) = normalize_profile_base_url(provider, input);
            assert_eq!(normalized, expected, "provider={provider}, input={input}");
        }
    }

    #[test]
    fn auto_complete_infers_provider_from_alias_and_domain() {
        for (alias, expected) in [
            ("gemini", "google"),
            ("qwen", "dashscope"),
            ("wanx", "dashscope"),
            ("ark", "seedream"),
            ("doubao", "seedream"),
            ("grok", "xai"),
            ("glm", "zhipu"),
            ("compatible", "openai-compat"),
            ("custom", "openai-compat"),
        ] {
            let mut draft = Profile {
                provider: format!("  {alias}  "),
                base_url: if expected == "openai-compat" {
                    "https://relay.example.com/v1".to_owned()
                } else {
                    String::new()
                },
                model: if expected == "openai-compat" {
                    "custom-image-1".to_owned()
                } else {
                    String::new()
                },
                ..Profile::default()
            };
            let (notes, _) = auto_complete_profile(&mut draft, &[]);
            assert_eq!(draft.provider, expected, "alias={alias}");
            assert!(!notes.is_empty());
        }

        for (domain, expected, expected_url) in [
            (
                "generativelanguage.googleapis.com",
                "google",
                "https://generativelanguage.googleapis.com/v1beta/interactions",
            ),
            ("api.openai.com", "openai", "https://api.openai.com/v1"),
            (
                "dashscope.aliyuncs.com",
                "dashscope",
                "https://dashscope.aliyuncs.com/api/v1",
            ),
            (
                "ark.cn-beijing.volces.com",
                "seedream",
                "https://ark.cn-beijing.volces.com/api/v3",
            ),
            ("api.x.ai", "xai", "https://api.x.ai/v1"),
            (
                "open.bigmodel.cn",
                "zhipu",
                "https://open.bigmodel.cn/api/paas/v4",
            ),
            (
                "relay.example.com",
                "openai-compat",
                "https://relay.example.com/v1",
            ),
        ] {
            let mut draft = Profile {
                provider: String::new(),
                base_url: domain.to_owned(),
                model: if expected == "openai-compat" {
                    "flux-relay".to_owned()
                } else {
                    String::new()
                },
                ..Profile::default()
            };
            let _ = auto_complete_profile(&mut draft, &[]);
            assert_eq!(draft.provider, expected, "domain={domain}");
            assert_eq!(draft.base_url, expected_url, "domain={domain}");
        }
    }

    #[test]
    fn auto_complete_generates_label_syncs_models_and_fills_blank_capabilities() {
        let (mut app, _) = test_studio_app();
        app.profiles.push(Profile {
            id: "profile-1".to_owned(),
            ..Profile::default()
        });
        let mut custom_cap = api::ModelCapabilities::default();
        custom_cap.sizes = vec!["1024x1024".to_owned()];
        custom_cap.edit_support = false;

        let mut models = std::collections::BTreeMap::new();
        models.insert("blank-model".to_owned(), api::ModelCapabilities::default());
        models.insert("custom-model".to_owned(), custom_cap.clone());

        app.profile_draft = Profile {
            id: "  ".to_owned(),
            label: "   ".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: " relay.example.com/v1/images/generations ".to_owned(),
            model: "  default-img  ".to_owned(),
            text_model: Some("   ".to_owned()),
            models,
            credential_configured: None,
        };
        app.model_sizes.insert("blank-model".to_owned(), String::new());
        app.model_size_tables.insert("blank-model".to_owned(), "{}".to_owned());

        let notes = app.auto_complete_profile_draft();
        assert!(!notes.is_empty());
        assert_eq!(app.profile_draft.id, "profile-2");
        assert_eq!(app.profile_draft.label, "OpenAI 兼容 · relay.example.com");
        assert_eq!(app.profile_draft.base_url, "https://relay.example.com/v1");
        assert_eq!(app.profile_draft.model, "default-img");
        assert_eq!(app.profile_draft.text_model, None);

        // 默认模型自动进入模型表并带完整能力
        let default_cap = app.profile_draft.models.get("default-img").expect("default model synced");
        assert!(default_cap.edit_support);
        assert!(default_cap.gif_support);
        assert!(default_cap.supports_custom_size);
        assert!(default_cap.qualities.is_empty());
        assert_eq!(default_cap.size_table.len(), 7);

        // 空壳模型自动填充，同时清理旧文本框缓存
        let blank_cap = app.profile_draft.models.get("blank-model").expect("blank model filled");
        assert!(!is_blank_model_capabilities(blank_cap));
        assert!(blank_cap.edit_support);
        assert!(!app.model_sizes.contains_key("blank-model"));
        assert!(!app.model_size_tables.contains_key("blank-model"));

        // 用户显式改过的非空壳模型不被覆盖
        let preserved = app.profile_draft.models.get("custom-model").expect("custom model preserved");
        assert_eq!(preserved.sizes, vec!["1024x1024".to_owned()]);
        assert!(!preserved.edit_support);
    }

    #[test]
    fn recommended_model_capabilities_covers_all_seven_providers_with_valid_size_tables() {
        let providers = [
            ("openai", "gpt-image-2", true, true, true),
            ("openai-compat", "relay-img", true, true, true),
            ("google", "gemini-3.1-flash-image", true, false, false),
            ("seedream", "doubao-seedream-5-0-260128", true, false, false),
            ("dashscope", "qwen-image-3.0", true, false, false),
            ("xai", "grok-imagine-image", true, false, false),
            ("zhipu", "glm-image", false, false, false),
        ];
        for (provider, model, expect_edit, expect_gif, expect_custom) in providers {
            let cap = recommended_model_capabilities(provider, model);
            assert_eq!(cap.edit_support, expect_edit, "provider={provider}");
            assert_eq!(cap.gif_support, expect_gif, "provider={provider}");
            assert_eq!(cap.supports_custom_size, expect_custom, "provider={provider}");
            assert!(!cap.sizes.is_empty(), "provider={provider} sizes empty");
            assert!(!cap.output_formats.is_empty(), "provider={provider} formats empty");
            assert!(
                cap.size_table.len() >= 7,
                "provider={provider} expected >=7 ratios, got {}",
                cap.size_table.len()
            );
            assert!(
                valid_image_gen_size_table(&cap.size_table),
                "provider={provider} produced invalid size_table"
            );
            for tiers in cap.size_table.values() {
                for dim in tiers.values() {
                    let (w_str, h_str) = dim.split_once('x').expect("WIDTHxHEIGHT");
                    let w: u32 = w_str.parse().expect("width u32");
                    let h: u32 = h_str.parse().expect("height u32");
                    assert_eq!(format!("{w}x{h}"), *dim);
                    assert!(w <= 8192 && h <= 8192 && u64::from(w) * u64::from(h) <= 33_554_432);
                }
            }
            if provider == "openai-compat" {
                assert!(cap.qualities.is_empty(), "openai-compat qualities must stay empty");
                assert_eq!(cap.output_formats, vec!["png", "jpeg", "webp", "gif"]);
                assert_eq!(cap.size_table["1:1"]["1K"], "1024x1024");
                assert_eq!(cap.size_table["1:1"]["2K"], "2048x2048");
                assert_eq!(cap.size_table["16:9"]["2K"], "2048x1152");
            }
        }
        // Seedream pro 模型独立档位校验
        let pro = recommended_model_capabilities("seedream", "doubao-seedream-5-0-pro-260128");
        assert!(pro.size_table["1:1"].contains_key("1.5K"));
        assert!(valid_image_gen_size_table(&pro.size_table));
    }

    #[test]
    fn one_step_save_profile_chains_pending_credential_and_syncs_refreshed_profile() {
        let (mut app, work_rx) = test_studio_app();
        app.image_model = "old-channel-model".to_owned();
        app.image_size = "512x512".to_owned();
        app.image_ratio = "4:3".to_owned();
        app.image_tier = "512".to_owned();
        app.profile_draft = Profile {
            id: "relay-1".to_owned(),
            label: String::new(),
            provider: "openai-compat".to_owned(),
            base_url: "relay.example.com".to_owned(),
            model: "flux-pro".to_owned(),
            ..Profile::default()
        };
        app.provider_credential = "EXAMPLE-relay-key-123".to_owned();

        assert!(app.submit_profile_save(false));
        // 密钥明文输入框已清零并转入 pending_credential_save
        assert!(app.provider_credential.is_empty());
        assert_eq!(
            app.pending_credential_save.as_ref().map(|(id, _)| id.as_str()),
            Some("relay-1")
        );
        // 第一个发出的请求是完善后的 SaveProfile
        let first_work = work_rx.try_recv().expect("SaveProfile queued");
        assert_eq!(first_work.label, "profile_save");
        match first_work.call {
            ApiCall::SaveProfile { id, profile } => {
                assert_eq!(id, "relay-1");
                assert_eq!(profile.base_url, "https://relay.example.com/v1");
                assert_eq!(profile.label, "OpenAI 兼容 · relay.example.com");
                assert!(profile.models["flux-pro"].edit_support);
            }
            _ => panic!("expected ApiCall::SaveProfile"),
        }

        // 模拟 Core 返回 profile_save 成功 -> 自动续发 SaveProfileCredential 与 Profiles 刷新
        let ctx = egui::Context::default();
        app.accept_result(
            &ctx,
            WorkResult {
                section: Section::Profiles,
                label: "profile_save".to_owned(),
                result: Ok(ApiReply {
                    http_status: 200,
                    body: serde_json::json!({"status": "succeeded", "data": {"id": "relay-1"}}),
                    request_id: None,
                    downloaded_asset: None,
                    thumbnail_preview: None,
                }),
            },
        );
        assert!(app.pending_credential_save.is_none());
        assert!(app.save_status.contains("正在写入密钥"));

        let second_work = work_rx.try_recv().expect("SaveProfileCredential queued");
        assert_eq!(second_work.label, "provider_credential_save");
        match second_work.call {
            ApiCall::SaveProfileCredential { id, credential } => {
                assert_eq!(id, "relay-1");
                assert_eq!(credential.as_str(), "EXAMPLE-relay-key-123");
            }
            _ => panic!("expected ApiCall::SaveProfileCredential"),
        }
        let third_work = work_rx.try_recv().expect("Profiles refresh queued");
        assert_eq!(third_work.label, "profiles");

        // 模拟 Core 刷新返回规范化后的完整渠道（含 credentialConfigured = true）
        let refreshed_caps = recommended_model_capabilities("openai-compat", "flux-pro");
        app.accept_result(
            &ctx,
            WorkResult {
                section: Section::Profiles,
                label: "profiles".to_owned(),
                result: Ok(ApiReply {
                    http_status: 200,
                    body: serde_json::json!({
                        "status": "succeeded",
                        "data": {
                            "profiles": [{
                                "id": "relay-1",
                                "label": "OpenAI 兼容 · relay.example.com",
                                "provider": "openai-compat",
                                "baseUrl": "https://relay.example.com/v1",
                                "model": "flux-pro",
                                "models": { "flux-pro": refreshed_caps },
                                "credentialConfigured": true
                            }]
                        }
                    }),
                    request_id: None,
                    downloaded_asset: None,
                    thumbnail_preview: None,
                }),
            },
        );
        assert_eq!(app.selected_profile_id, "relay-1");
        assert_eq!(app.profile_draft.credential_configured, Some(true));
        assert_eq!(app.profile_draft.base_url, "https://relay.example.com/v1");
        assert_eq!(app.image_model, "flux-pro");
        assert!(app.image_size.is_empty());
        assert!(app.image_ratio.is_empty());
        assert!(!app.sync_draft_on_profiles_refresh);
    }

    #[test]
    fn one_step_save_restores_credential_when_profile_save_fails() {
        let (mut app, _work_rx) = test_studio_app();
        app.profile_draft = Profile {
            id: "relay-fail".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: "https://relay.example.com/v1".to_owned(),
            model: "flux-pro".to_owned(),
            ..Profile::default()
        };
        app.provider_credential = "EXAMPLE-keep-me".to_owned();
        assert!(app.submit_profile_save(false));
        assert!(app.provider_credential.is_empty());

        let ctx = egui::Context::default();
        app.accept_result(
            &ctx,
            WorkResult {
                section: Section::Profiles,
                label: "profile_save".to_owned(),
                result: Err(ApiError {
                    code: "invalid_request".to_owned(),
                    message: "bad request".to_owned(),
                    request_id: None,
                }),
            },
        );
        assert!(app.pending_credential_save.is_none());
        assert_eq!(app.provider_credential, "EXAMPLE-keep-me");
        assert!(app.save_status.contains("保存失败"));
    }

    #[test]
    fn profile_readiness_reports_missing_items_and_ready_state() {
        let mut draft = Profile {
            id: "profile-1".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: String::new(),
            model: String::new(),
            ..Profile::default()
        };
        let r1 = evaluate_profile_readiness(&draft, &[], false);
        assert!(!r1.all_ready);
        assert!(r1.provider_ok);
        assert!(!r1.base_url_ok);
        assert!(!r1.model_ok);
        assert!(r1.headline.contains("服务地址"));
        assert!(r1.headline.contains("服务商密钥"));

        // 自动完善并填写了待写入密钥但尚未入库 -> 不误报全绿，而是提醒点保存
        draft.base_url = "relay.example.com".to_owned();
        draft.model = "flux-pro".to_owned();
        let _ = auto_complete_profile(&mut draft, &[]);
        let r2 = evaluate_profile_readiness(&draft, &[], true);
        assert!(!r2.all_ready);
        assert!(r2.credential_pending);
        assert!(r2.headline.contains("保存渠道并写入密钥"));

        // 入库且密钥已配置 -> 全绿就绪
        draft.credential_configured = Some(true);
        let saved = vec![draft.clone()];
        let r3 = evaluate_profile_readiness(&draft, &saved, false);
        assert!(r3.all_ready);
        assert!(r3.headline.contains("渠道配置完整"));
    }

    #[test]
    fn resolved_capabilities_and_effective_size_table_fallback_beyond_gpt_image_2() {
        let profile = Profile {
            id: "relay-1".to_owned(),
            provider: "dashscope".to_owned(),
            base_url: "https://dashscope.aliyuncs.com/api/v1".to_owned(),
            model: "qwen-image-3.0".to_owned(),
            models: [("qwen-image-3.0".to_owned(), api::ModelCapabilities::default())]
                .into_iter()
                .collect(),
            ..Profile::default()
        };
        let caps = resolved_model_capabilities(&profile, "qwen-image-3.0");
        assert!(caps.edit_support);
        assert_eq!(caps.size_table.len(), 7);
        assert_eq!(caps.size_table["16:9"]["2K"], "2048x1152");

        let table = effective_size_table(&profile, "qwen-image-3.0", &api::ModelCapabilities::default());
        assert_eq!(table.len(), 7);
        assert_eq!(table["1:1"]["1K"], "1024x1024");
    }

    #[test]
    fn partial_flag_only_capabilities_are_completed_and_sunburst_26_gets_4k_and_ultra() {
        // 仅勾选 edit_support/gif_support 而缺少 sizes/size_table 时必须视为待补全
        let flag_only = api::ModelCapabilities {
            edit_support: true,
            gif_support: true,
            ..Default::default()
        };
        assert!(is_blank_model_capabilities(&flag_only));

        let mut draft = Profile {
            id: "relay-sunburst".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: "https://relay.example.com/v1".to_owned(),
            model: "gpt-image-2.6-sunburst".to_owned(),
            models: [("gpt-image-2.6-sunburst".to_owned(), flag_only)]
                .into_iter()
                .collect(),
            ..Profile::default()
        };
        let readiness_before = evaluate_profile_readiness(&draft, &[], true);
        assert!(!readiness_before.model_ok);

        let _ = auto_complete_profile(&mut draft, &[]);
        let completed = draft.models.get("gpt-image-2.6-sunburst").expect("model completed");
        assert!(!is_blank_model_capabilities(completed));
        assert!(completed.edit_support);
        assert!(completed.gif_support);
        assert!(completed.supports_custom_size);
        assert_eq!(completed.size_table["16:9"]["4K"], "3840x2160");
        assert_eq!(completed.size_table["9:16"]["4K"], "2160x3840");
        assert_eq!(completed.qualities, vec!["auto", "low", "medium", "high", "ultra"]);

        let readiness_after = evaluate_profile_readiness(&draft, &[], true);
        assert!(readiness_after.model_ok);
    }

    #[test]
    fn all_eleven_sections_have_unique_icons_and_loopback_tts_detection_works() {
        assert_eq!(Section::ALL.len(), 11);
        assert_eq!(Section::ALL.len(), theme::ENTRY_TINTS.len());
        let mut seen = HashSet::new();
        for sec in Section::ALL {
            let icon_idx = sec.icon_index();
            assert!(icon_idx < theme::ENTRY_TINTS.len());
            assert!(seen.insert(icon_idx), "duplicate icon_index for {sec:?}");
        }
        assert_eq!(Section::Home.icon_index(), 0);
        assert_eq!(Section::Profiles.icon_index(), 9);
        assert_eq!(Section::RigStudio.icon_index(), 10);
        assert_eq!(Section::RigStudio.title(), "灵动工坊");
        for slug in ["rig", "rig-studio", "live2d", "soulrig", "灵动工坊"] {
            assert_eq!(Section::from_slug(slug), Some(Section::RigStudio));
        }

        assert!(crate::video_studio::is_loopback_tts_url("http://127.0.0.1:8899/v1"));
        assert!(crate::video_studio::is_loopback_tts_url("http://localhost:8899/v1"));
        assert!(crate::video_studio::is_loopback_tts_url("http://[::1]:8899/v1"));
        assert!(!crate::video_studio::is_loopback_tts_url("https://api.openai.com/v1"));
        assert!(!crate::video_studio::is_loopback_tts_url(""));
    }
}
