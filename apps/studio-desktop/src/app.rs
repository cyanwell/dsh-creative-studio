use crate::brand;
use crate::api::{
    self, ApiCall, ApiClient, ApiError, ApiReply, ComfyAction, CredentialProvider, DEFAULT_ORIGIN,
    GalleryItem, ImageEditMetadata, ImageGenerationRequest, JobReceipt, Profile, ProfileUpdate, PromptCompileRequest,
    PromptExpandRequest, PromptParseRequest, VideoEdit, VideoProjectCreateRequest,
};
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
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
const BG: Color32 = Color32::from_rgb(10, 14, 24);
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
    PromptWorkbench,
    ComfyUi,
    Video,
    Profiles,
}

impl Section {
    const ALL: [Self; 7] = [
        Self::Home,
        Self::Gallery,
        Self::CloudImage,
        Self::PromptWorkbench,
        Self::ComfyUi,
        Self::Video,
        Self::Profiles,
    ];

    /// 从 slug 还原一个 Section —— 给 `CREATIVE_STUDIO_SECTION` 用。
    ///
    /// 存在的理由有两条，都不是为了测试：
    ///   1. 别的程序（DSH 插件、快捷方式）可以直接把人送到某一页，
    ///      而不是让他打开后再自己点。
    ///   2. 截图/验收时可以指定停在哪一页 —— 之前为了拍「渠道设置」
    ///      用模拟鼠标点击，那套在 egui 上不可靠（合成帧不变）。
    fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "home" | "创作首页" => Some(Self::Home),
            "gallery" | "作品图库" => Some(Self::Gallery),
            "cloud" | "cloud-image" | "云端生图" => Some(Self::CloudImage),
            "prompt" | "prompt-workbench" | "提示词工坊" => Some(Self::PromptWorkbench),
            "comfyui" | "comfy" | "本地丹房" => Some(Self::ComfyUi),
            "video" | "视频剪辑" => Some(Self::Video),
            "profiles" | "channels" | "渠道设置" => Some(Self::Profiles),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Home => "创作首页",
            Self::Gallery => "作品图库",
            Self::CloudImage => "云端生图",
            Self::PromptWorkbench => "提示词工坊",
            Self::ComfyUi => "本地丹房",
            Self::Video => "视频剪辑",
            Self::Profiles => "渠道设置",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Home => "最近作品与创作入口",
            Self::Gallery => "浏览、搜索、收藏全部作品",
            Self::CloudImage => "生成图片或用参考图编辑",
            Self::PromptWorkbench => "整理、解析并编译提示词",
            Self::ComfyUi => "检查本地引擎与模型状态",
            Self::Video => "视频项目、时间线和导出",
            Self::Profiles => "渠道地址、模型能力与凭据",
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
    work_tx: mpsc::Sender<WorkItem>,
    result_rx: mpsc::Receiver<WorkResult>,
    results: HashMap<String, ResultView>,
    core_state: String,
    core_tone: Color32,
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
    /// 拉回来的模型名（点一下填进「模型名称」）。
    discovered_models: Vec<String>,
    /// 图库页：下一页游标；None 表示到底
    gallery_next_cursor: Option<String>,
    /// 图库页：上一页请求使用的游标（用于「加载更多」）
    gallery_page_cursor: Option<String>,
    /// 图库页：满足条件的总条数
    gallery_total: usize,
    gallery_open_after_download: HashSet<String>,
    gallery_save_targets: HashMap<String, PathBuf>,
    save_status: String,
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
        let mut app = Self {
            // 起始页固定为首页。
            // 曾经用 CREATIVE_STUDIO_START 环境变量覆盖起始页（为了截图方便），
            // 但那条路径会让窗口创建成 6×6 的空壳 —— 一个只为验收服务的开关
            // 反过来破坏验收，不如去掉。
            // 允许从环境变量指定打开的页：`CREATIVE_STUDIO_SECTION=profiles`。
        // 写错了就当没写，回首页 —— 一个错的环境变量不该让程序起不来。
        selected: std::env::var("CREATIVE_STUDIO_SECTION")
            .ok()
            .and_then(|slug| Section::from_slug(&slug))
            .unwrap_or(Section::Home),
            auto_spawn_attempted: false,
            core_recheck_at: None,
            core_recheck_left: 0,
            core_connected: false,
            brand_logo: None,
            brand_hero: None,
            pending_first_paint: false,
            api_origin: api_origin_for_port(std::env::var("CREATIVE_STUDIO_PORT").ok().as_deref()),
            pairing_token: String::new(),
            pairing_feedback: None,
            credentials,
            provider_credential: String::new(),
            work_tx,
            result_rx,
            results: HashMap::new(),
            core_state: "正在检查 Core 连接".to_owned(),
            core_tone: WARN,
            font_status,
            backdrop: theme::Backdrop::default(),
            show_connection: false,
            profiles: Vec::new(),
            selected_profile_id: String::new(),
            profile_draft: Profile {
                id: "default".to_owned(),
                label: "默认渠道".to_owned(),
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
            gallery_media: String::new(),
            gallery_favorite_only: false,
        gallery_model_filter: None,
        gallery_model_facets: Vec::new(),
        inspiration_cases: Vec::new(),
        inspiration_categories: Vec::new(),
        inspiration_query: String::new(),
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
        // CREATIVE_STUDIO_GALLERY_3D=1 时直接进三维；再给 =2 就直接聚焦第 0 张。
        // 后者只为截图验收：应用内的点击在自动化里打不进 egui。
        gallery_carousel: {
            let mut carousel = crate::gallery3d::Carousel::default();
            if std::env::var("CREATIVE_STUDIO_GALLERY_3D").is_ok_and(|v| v == "2") {
                carousel.focus_on(0);
                carousel.zoom = 1.0;
            }
            carousel
        },
        // 默认二维。CREATIVE_STUDIO_GALLERY_3D=1 时直接进三维 ——
        // 这条只为截图验收存在：应用内的按钮点击在自动化里打不进 egui。
        gallery_3d: std::env::var("CREATIVE_STUDIO_GALLERY_3D").is_ok_and(|v| v == "1" || v == "2"),
        discovered_models: Vec::new(),
            image_count: 1,
            gallery_next_cursor: None,
            gallery_page_cursor: None,
            gallery_total: 0,
            gallery_open_after_download: HashSet::new(),
            gallery_save_targets: HashMap::new(),
            save_status: String::new(),
        };
        app.refresh_all();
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
        self.selected = section;
        if entering_gallery && !self.gallery_loading {
            self.queue_gallery_page();
        }
    }

    fn queue_gallery_refresh(&mut self) {
        self.gallery_thumbnail_requested.clear();
        self.gallery_preview_requested.clear();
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
        // ★ 必须同时清掉去重集合。原来只清了列表：上一轮留下的 key 还在里面，
        // 于是新列表的缩略图请求全被当作"已经请求过"挡掉 —— 表现就是
        // 网格里只有第一张有图、其余永远是空框。
        self.gallery_thumbnail_requested.clear();
        self.gallery_preview_requested.clear();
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
        if !append {
            self.gallery_items.clear();
        }
        let incoming = page.items.len();
        for item in page.items {
            self.gallery_items.push(GalleryEntry { item, texture: None, thumbnail_loading: false, preview: None, preview_loading: false });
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
        if self.gallery_items.get(index).is_some_and(|entry| entry.texture.is_some()) || !self.gallery_thumbnail_requested.insert(key.clone()) { return; }
        if let Some(entry) = self.gallery_items.get_mut(index) { entry.thumbnail_loading = true; }
        self.queue(
            Section::Home,
            &format!("gallery_thumbnail:{key}"),
            ApiCall::GalleryThumbnail { job_id: item.job_id, asset_id: item.asset_id, edge: Some(640) },
        );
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

    fn finish_gallery_asset_actions(&mut self, key: &str, source: &PathBuf) {
        if self.gallery_open_after_download.remove(key) {
            if let Err(error) = open_asset_with_system(source) {
                self.save_status = "无法在系统应用中打开该文件，请检查系统文件关联设置。".to_owned();
            }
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
                    self.gallery_thumbnail_requested.remove(key);
                    if let Some(entry) = self.gallery_items.iter_mut().find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key) {
                        entry.thumbnail_loading = false;
                    }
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
                            self.gallery_items = items.into_iter().take(8)
                                .map(|item| GalleryEntry { item, texture: None, thumbnail_loading: false, preview: None, preview_loading: false }).collect();
                            self.gallery_selected = 0;
                            self.gallery_thumbnail_requested.clear();
                            // ★ 每一张都要请求，不能只请求第 0 张。
                            //   踩过：这里原来只 queue(0)，于是首页那排缩略图里
                            //   只有第一张有画面，其余全是空白卡片 —— 而接口本身是好的
                            //   （直连 /thumbnail 返回 200 与 83KB PNG），纯属前端没去要。
                            //   请求会经由 gallery_thumbnail_requested 去重，重复调用无害。
                            for index in 0..self.gallery_items.len() {
                                self.queue_gallery_thumbnail(index);
                            }
                        } else {
                            tone = ERR;
                            status = "Core 返回的最近作品列表格式无效。".to_owned();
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
                if let Some(asset_id) = label.strip_prefix("canvas_texture:") {
                    // 画布的缩略图：解出来直接进画布缓存，不进图库。
                    // 两边各存一份是有意的 —— 图库翻页清空时画布不该掉图。
                    let asset_id = asset_id.to_owned();
                    if let Some(preview) = reply.thumbnail_preview.take() {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [preview.width, preview.height],
                            &preview.rgba,
                        );
                        let texture = ctx.load_texture(
                            format!("canvas_{}", asset_id.replace(':', "_")),
                            image,
                            egui::TextureOptions::LINEAR,
                        );
                        self.canvas_textures.insert(asset_id.clone(), texture);
                    } else {
                        // 失败就放开占位，下一帧还能重试。
                        self.canvas_texture_requested.remove(&asset_id);
                    }
                }
                if let Some(key) = label.strip_prefix("gallery_thumbnail:") {
                    let is_selected = self.gallery_items.get(self.gallery_selected)
                        .is_some_and(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key);
                    // ★ 所有缩略图都要载入纹理，而不只是选中那张。
                    // 原来只在 is_selected 时建纹理，图库里就只有第一张能显示，
                    // 其余永远是"…"。毛玻璃底板仍然只给选中项算（那个开销大）。
                    let texture = reply.thumbnail_preview.take().map(|preview| {
                        let image = egui::ColorImage::from_rgba_unmultiplied([preview.width, preview.height], &preview.rgba);
                        if is_selected {
                            // 模糊只在这一刻算一次，之后每帧只是纹理采样
                            self.backdrop.rebuild(ctx, &image, key);
                        }
                        ctx.load_texture(format!("gallery_{}", key.replace(':', "_")), image, egui::TextureOptions::LINEAR)
                    });
                    let texture_loaded = texture.is_some();
                    if let Some(entry) = self.gallery_items.iter_mut().find(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id) == key) {
                        entry.thumbnail_loading = false;
                        entry.texture = texture;
                    }
                    if !is_selected || !texture_loaded { self.gallery_thumbnail_requested.remove(key); }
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
                    if let Some(key) = label.strip_prefix("gallery_thumbnail:") {
                        // Core 的缩略图信号量只有 2，并发一高就回 503 busy。
                        // 失败不能就这么算了 —— 排进重试队列，退避后再来，
                        // 否则那几张永远停在"载入中"。
                        self.gallery_thumbnail_requested.remove(key);
                        let attempt = self
                            .gallery_retry
                            .iter()
                            .find(|(existing, _, _)| existing == key)
                            .map(|(_, _, count)| count.saturating_add(1))
                            .unwrap_or(1);
                        if attempt <= 6 {
                            let delay_ms = 180u64 * u64::from(attempt);
                            self.gallery_retry.retain(|(existing, _, _)| existing != key);
                            self.gallery_retry.push((key.to_owned(), Instant::now() + Duration::from_millis(delay_ms), attempt));
                        }
                    }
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
                if reply.http_status < 400 && tone != ERR {
                    match label.as_str() {
                        "profile_save" | "provider_credential_save" | "provider_credential_clear" => {
                            // ★ 这三件事**必须有回执**。
                            //
                            //   原来保存完只默默刷新列表 —— 用户点了「保存密钥」，
                            //   界面什么都不说，他不知道自己存成没存成，只能去猜。
                            //   而密钥这种东西「猜」的代价很高：猜存上了，真去出图，
                            //   报 401；猜没存上，又去存一遍。
                            //
                            //   一句话说清「存了 / 清了」，比任何动画都有用。
                            self.save_status = match label.as_str() {
                                "profile_save" => "渠道信息已保存".to_owned(),
                                "provider_credential_save" => {
                                    "密钥已写入 Core（存入系统凭据管理器，界面不回显）".to_owned()
                                }
                                _ => "密钥已清除".to_owned(),
                            };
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
                        self.core_state = if ready { "Core 已就绪" } else { "Core 未就绪" }.to_owned();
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
                        if let Some(profile) = self.profiles.iter().find(|profile| profile.id == self.selected_profile_id) {
                            self.profile_draft.credential_configured = profile.credential_configured;
                        }
                        if self.selected_profile_id.is_empty() {
                            if let Some(profile) = self.profiles.first() {
                                self.selected_profile_id = profile.id.clone();
                                self.profile_draft = profile.clone();
                                self.image_model = profile.model.clone();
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
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for profile in &self.profiles {
                    let label = format!("{} · {}", profile.label, profile.id);
                    if ui
                        .selectable_label(self.selected_profile_id == profile.id, label)
                        .clicked()
                    {
                        self.selected_profile_id = profile.id.clone();
                        self.image_model = profile.model.clone();
                        self.image_size.clear();
                        self.image_ratio.clear();
                        self.image_tier.clear();
                        self.use_custom_size = false;
                        self.image_quality.clear();
                        self.image_format.clear();
                        self.gif_mode = false;
                    }
                }
                if self.profiles.is_empty() {
                    ui.label(RichText::new("请先从 Core 加载渠道").color(MUTED));
                }
            });
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(16, 22, 34, 170))
                    .inner_margin(egui::Margin::symmetric(16, 11)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // ★ 顶栏的品牌位：logo + 名字。
                    //
                    //   logo 是编译期嵌进二进制的（见 brand.rs），所以这里不需要
                    //   任何路径、也不需要担心发布包里少文件。
                    //   图裂了就不画 —— 一个字也不能因为它消失。
                    // 纹理句柄缓存在 self 上：`load_texture` 每帧调用会不断生成新纹理，
                    // 把显存吃光。第一次取到就留着。
                    if self.brand_logo.is_none() {
                        self.brand_logo = brand::logo().map(|image| {
                            ui.ctx().load_texture(
                                "brand_logo",
                                egui::ColorImage::from_rgba_unmultiplied(
                                    [image.width, image.height],
                                    &image.rgba,
                                ),
                                egui::TextureOptions::LINEAR,
                            )
                        });
                    }
                    if let Some(logo) = &self.brand_logo {
                        let (logo_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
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
                    // 状态点 + 一句状态，取代原来那一整行表单
                    let dot = if self.core_tone == OK { theme::OK } else if self.core_tone == ERR { theme::ERR } else { theme::WARN };
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(rect.center(), 4.0, dot);
                    ui.label(RichText::new(&self.core_state).color(theme::DIM).size(13.0));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 顶栏只放"此刻要用的动作"，用文字按钮而不是系统 toggle —— toggle 在深底上像表单控件。
                        let ghost = |ui: &mut egui::Ui, label: &str| {
                            ui.add(egui::Button::new(RichText::new(label).size(theme::text::MICRO).color(theme::DIM))
                                .corner_radius(egui::CornerRadius::same(8))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE))
                        };
                        if ghost(ui, "刷新").clicked() { self.refresh_all(); }
                        ui.add_space(6.0);
                        let conn_label = if self.show_connection { "收起连接" } else { "连接设置" };
                        if ghost(ui, conn_label).clicked() { self.show_connection = !self.show_connection; }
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
                }
            });
    }

    fn draw_navigation(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .resizable(false)
            .exact_width(208.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(14, 20, 32, 180))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("工作台").size(11.0).strong().color(MUTED));
                ui.add_space(8.0);
                for (index, section) in Section::ALL.iter().enumerate() {
                    let selected = self.selected == *section;
                    // 自绘导航项：图标 + 文字 + 选中竖条。Button 里塞不下图标，且行内排版不可控。
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(180.0, 40.0), egui::Sense::click());
                    let hovered = response.hovered();
                    let painter = ui.painter();
                    let radius = egui::CornerRadius::same(theme::RADIUS_SMALL);
                    // 悬停与选中都走弹簧：底色淡入、指示条从左侧滑出，而不是硬切
                    let hov = theme::hover_progress(ui.ctx(), ("nav_hover", index), hovered);
                    let sel = theme::hover_progress(ui.ctx(), ("nav_sel", index), selected);
                    if hov > 0.01 || sel > 0.01 {
                        let alpha = (12.0 * hov + 58.0 * sel) as u8;
                        painter.rect_filled(
                            rect,
                            radius,
                            Color32::from_rgba_unmultiplied(70, 110, 180, alpha),
                        );
                    }
                    if sel > 0.01 {
                        // 指示条高度与位置随弹簧推进，选中切换时有"长出来"的感觉
                        let bar_h = (rect.height() - 20.0) * theme::swift(sel);
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(rect.left() - 8.0, rect.center().y - bar_h * 0.5),
                            Vec2::new(3.0, bar_h),
                        );
                        painter.rect_filled(bar, egui::CornerRadius::same(2), theme::ACCENT);
                        // 指示条外侧一圈微光
                        painter.rect_filled(bar.expand(2.0), egui::CornerRadius::same(3), Color32::from_rgba_unmultiplied(63, 130, 240, (26.0 * sel) as u8));
                    }
                    let tint = if selected { theme::ENTRY_TINTS[index.min(5)] } else { theme::FAINT };
                    theme::glyph(painter, egui::pos2(rect.left() + 18.0, rect.center().y), index as u8, tint);
                    painter.text(
                        egui::pos2(rect.left() + 36.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        section.title(),
                        egui::FontId::proportional(theme::text::BODY),
                        if selected { theme::INK } else { theme::DIM },
                    );
                    if hovered { ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand); }
                    if response.clicked() { self.go_to(*section); }
                    ui.add_space(2.0);
                }
                ui.add_space(18.0);
                ui.separator();
                ui.label(RichText::new("Core 状态").size(11.0).strong().color(MUTED));
                ui.add_space(5.0);
                ui.label(RichText::new(&self.core_state).color(self.core_tone));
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
                if !job_rows.is_empty() {
                    ui.add_space(12.0);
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
                // ★ 这里原来常年挂着三行字：加载了哪些中文字体、不依赖 DSH 运行时、
                //   凭据由 Core 管理。那是我自己看了有用的信息，对用户是**噪音** ——
                //   它让一个做完的软件看起来像还在调试。
                //
                //   现在只在**真的出问题**时说话（字体没找到，界面会显示成方框，
                //   那时用户必须知道为什么）。其余情况留白。
                if self.font_status.starts_with("未找到") {
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                        ui.label(
                            RichText::new("中文字体缺失，界面可能显示为方框")
                                .small()
                                .color(WARN),
                        );
                    });
                }
            });
    }

    fn draw_content(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                // 内容区保持透明：背景层已经铺好，这里再填色会把玻璃压成一块实底。
                egui::Frame::new().inner_margin(egui::Margin::symmetric(26, 20)),
            )
            .show(ctx, |ui| {
                // ★ 背景层必须真的画出来。之前这里只有一句注释说"已经铺好"，
                // 而 paint_backdrop 从来没有被调用过 —— 于是整屏是纯色 BG，
                // 玻璃没有任何光可透，写再多玻璃参数都只是换个灰。
                let screen = ui.max_rect();
                let time = ui.ctx().input(|i| i.time);
                // hero 封面图留空：现在还没有"整窗大背景图"的数据源，
                // 先把渐变与光斑铺上 —— 这是玻璃能不能成立的前提。
                theme::paint_backdrop(ui.painter(), screen, time, true, None);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(self.selected.title()).size(theme::text::DISPLAY).color(TEXT));
                                ui.add_space(2.0);
                                ui.label(RichText::new(self.selected.subtitle()).size(theme::text::CAPTION).color(FAINT));
                            });
                            // 原来这里写着「原生 Rust · eframe/egui」——
                            // 那是技术栈，不是用户需要知道的事。删掉。
                        });
                        ui.add_space(theme::space::L);
                        match self.selected {
                            Section::Home => self.draw_home(ui),
            Section::Gallery => self.draw_gallery(ui),
                            Section::CloudImage => self.draw_cloud_image(ui),
                            Section::PromptWorkbench => self.draw_prompt_workbench(ui),
                            Section::ComfyUi => self.draw_comfy(ui),
                            Section::Video => self.draw_video(ui),
                            Section::Profiles => self.draw_profiles(ui),
                        }
                    });
            });
    }

    fn draw_home(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                // 区块标题从属于页头，字号必须比页头小一级
                ui.label(RichText::new("最近作品").size(theme::text::SUBTITLE).color(TEXT));
                ui.add_space(1.0);
                ui.label(RichText::new("从 Core 获取的图片、GIF 与视频").size(theme::text::MICRO).color(FAINT));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // ★ 「打包下载」：把当前这一批存成一个 zip。
                //
                //   为什么是「全部」而不是多选：这个页面上一共 8 张，用户想带走的是「这一批」，
                //   让他一个个勾选再按下载，比直接给一个按钮更麻烦。多选留给图库页（后续）。
                //   没有作品时禁用，而不是点了报错。
                let can_bundle = !self.gallery_loading && !self.gallery_items.is_empty();
                if ui.add_enabled(can_bundle, egui::Button::new("打包下载")).clicked() {
                    let ids: Vec<String> = self
                        .gallery_items
                        .iter()
                        .map(|entry| format!("{}:{}", entry.item.job_id, entry.item.asset_id))
                        .collect();
                    // 让用户选存哪 —— 默认名带日期，他直接回车就行。
                    // 不引 chrono：desktop 的依赖里没有它，而为了一行文件名加一个 crate
                    // 不值得。用 Unix 秒数当后缀，够区分且不会撞名。
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_secs())
                        .unwrap_or(0);
                    let default_name = format!("studio-gallery-{stamp}.zip");
                    if let Some(destination) = rfd::FileDialog::new()
                        .add_filter("ZIP 压缩包", &["zip"])
                        .set_file_name(&default_name)
                        .save_file()
                    {
                        self.queue(
                            Section::Home,
                            "gallery_zip",
                            ApiCall::GalleryZip { asset_ids: ids, destination },
                        );
                    }
                }
                if ui.add_enabled(!self.gallery_loading, egui::Button::new("刷新作品列表")).clicked() {
                    self.gallery_loading = true;
                    self.queue(Section::Home, "gallery_recent", ApiCall::GalleryRecent { limit: 8 });
                }
                ui.label(RichText::new(&self.core_state).strong().color(self.core_tone));
            });
        });
        if self.core_tone == ERR {
            egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, WARN)).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.label(RichText::new("Core 尚未连接。请在与此程序相同的目录中运行 run-studio-server.cmd（或 start-studio.ps1）启动 Core。桌面端不会自动启动或管理 Core 的生命周期 —— 那是刻意的：GUI 崩掉不该把正在出图的任务一起带走。").color(TEXT));
            });
            ui.add_space(8.0);
        }
        let width = ui.available_width().max(300.0);
        // 没有作品时不要给一个巨大的空框 —— 那是首屏最大的一块"什么都没"，也是截图里最难看的部位。
        let has_works = !self.gallery_items.is_empty();
        // 空态时 hero 只做一条引导，不占首屏主角位置；有作品才展开成封面。
        //
        // ★ 高度从 0.42/520 收到 0.28/380：原来封面吃掉首屏一半，
        //   底下那排缩略图只剩一条缝 —— 而缩略图恰恰是「还能看到别的作品」的唯一入口。
        //   封面是橱窗，不是全部；留出呼吸和浏览的余地。
        // ★ 再收一档：0.28/380 在 1127 高的窗口里占 34%，
        //   加上下面那排缩略图和工作区入口，整页被塞满、几乎不能呼吸。
        //   封面是橱窗，看两眼就够了；把它压到 26%，让下面三块都有位置。
        let hero_height = if has_works {
            (width * 0.26).clamp(240.0, 330.0)
        } else {
            132.0
        };
        let hero_size = Vec2::new(width, hero_height);
        let (hero_rect, _) = ui.allocate_exact_size(hero_size, egui::Sense::hover());
        let selected = self.gallery_items.get(self.gallery_selected);
        let painter = ui.painter_at(hero_rect);
        // ★ 这里原来是纯色 from_rgb(18,24,38) —— 一整块死板的深蓝，把背景光全挡住，
        // 首页看上去就是"一个空盒子"。改成玻璃：透光、带内高光与投影。
        let hero_radius = egui::CornerRadius::same(theme::RADIUS_PANEL);
        for (spread, alpha) in [(14.0f32, 26u8), (7.0, 34), (3.0, 46)] {
            painter.rect_filled(
                hero_rect.expand(spread),
                egui::CornerRadius::same((theme::RADIUS_PANEL as f32 + spread) as u8),
                Color32::from_rgba_unmultiplied(4, 8, 20, alpha),
            );
        }
        // ★ 空态铺背景图，有作品时不铺。
        //
        //   爀曦的判断：背景太花会抢图的戏。他是对的 —— 这条引导条在有作品时
        //   显示的是封面大图，底下垫一层极光只会把画面搅浑。
        //   所以它只在「还没有第一件作品」那一刻出现，像空房间里的一束光。
        let showing_cover = selected.and_then(|e| e.texture.as_ref()).is_some();
        if !showing_cover && !has_works {
            if self.brand_hero.is_none() {
                self.brand_hero = brand::hero().map(|image| {
                    ui.ctx().load_texture(
                        "brand_hero",
                        egui::ColorImage::from_rgba_unmultiplied(
                            [image.width, image.height],
                            &image.rgba,
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
            }
            if let Some(tex) = &self.brand_hero {
                // 按「铺满」取 UV：图是 3:2、框更宽，横向铺满、纵向居中裁。
                let tex_ratio = tex.size()[0] as f32 / tex.size()[1] as f32;
                let box_ratio = hero_rect.width() / hero_rect.height().max(1.0);
                let uv = if box_ratio > tex_ratio {
                    let visible = tex_ratio / box_ratio;
                    let pad = (1.0 - visible) * 0.5;
                    egui::Rect::from_min_max(egui::pos2(0.0, pad), egui::pos2(1.0, 1.0 - pad))
                } else {
                    let visible = box_ratio / tex_ratio;
                    let pad = (1.0 - visible) * 0.5;
                    egui::Rect::from_min_max(egui::pos2(pad, 0.0), egui::pos2(1.0 - pad, 1.0))
                };
                painter.image(tex.id(), hero_rect, uv, Color32::from_rgba_unmultiplied(255, 255, 255, 210));
            } else {
                painter.rect_filled(hero_rect, hero_radius, theme::GLASS);
            }
            // 空态也给一点光，玻璃才有质感
            theme::paint_glass_sheen(&painter, hero_rect, theme::RADIUS_PANEL);
        } else if showing_cover {
            painter.rect_filled(hero_rect, hero_radius, Color32::from_rgb(12, 16, 24));
        } else {
            painter.rect_filled(hero_rect, hero_radius, theme::GLASS);
            theme::paint_glass_sheen(&painter, hero_rect, theme::RADIUS_PANEL);
        }
        painter.rect_stroke(hero_rect, hero_radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 26)), egui::StrokeKind::Inside);
        painter.line_segment(
            [egui::pos2(hero_rect.left() + 24.0, hero_rect.top() + 1.0), egui::pos2(hero_rect.right() - 24.0, hero_rect.top() + 1.0)],
            Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 44)),
        );
        if let Some(texture) = selected.and_then(|entry| entry.texture.as_ref()) {
            let image = texture.size_vec2();
            let target_aspect = hero_rect.width() / hero_rect.height();
            let image_aspect = image.x / image.y.max(1.0);
            let uv = if image_aspect > target_aspect {
                let crop = target_aspect / image_aspect;
                egui::Rect::from_min_max(egui::pos2((1.0 - crop) * 0.5, 0.0), egui::pos2((1.0 + crop) * 0.5, 1.0))
            } else {
                let crop = image_aspect / target_aspect;
                egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - crop) * 0.5), egui::pos2(1.0, (1.0 + crop) * 0.5))
            };
            // ★ 视差：鼠标移动时，封面图的取景窗口跟着轻微偏移，
            //   而叠在图上的文字（任务号、尺寸、标题）不动 ——
            //   一动一静之间就有了景深，这是最简单也最像「3D」的一招。
            //   0.035 是量出来的：再大图像会"飘"，再小看不出。
            let parallax = theme::pointer_parallax(ui.ctx(), hero_rect);
            // 平移 0.035 + 变焦 0.02：单靠平移像是"图在滑"，加上推拉才像镜头在动。
            theme::paint_dolly_image(&painter, texture.id(), hero_rect, uv, parallax, 0.035, 0.02);
            painter.line_segment(
                [egui::pos2(hero_rect.left() + 26.0, hero_rect.top() + 1.0), egui::pos2(hero_rect.right() - 26.0, hero_rect.top() + 1.0)],
                Stroke::new(1.0, theme::HIGHLIGHT),
            );
            let gradient_top = hero_rect.bottom() - hero_rect.height() * 0.58;
            let strips = 18;
            for index in 0..strips {
                let t = (index + 1) as f32 / strips as f32;
                let top = gradient_top + (hero_rect.bottom() - gradient_top) * index as f32 / strips as f32;
                let bottom = gradient_top + (hero_rect.bottom() - gradient_top) * (index + 1) as f32 / strips as f32;
                let alpha = (t * t * 232.0) as u8;
                painter.rect_filled(egui::Rect::from_min_max(egui::pos2(hero_rect.left(), top), egui::pos2(hero_rect.right(), bottom)), 0.0, Color32::from_rgba_unmultiplied(7, 9, 8, alpha));
            }
            // 有作品时将已模糊底板采样到作品信息区域，文字仍压在原有渐变上。
            let info_rect = egui::Rect::from_min_max(
                egui::pos2(hero_rect.left(), (hero_rect.bottom() - 144.0).max(hero_rect.top())),
                hero_rect.right_bottom(),
            );
            let clipped = painter.with_clip_rect(info_rect.intersect(painter.clip_rect()));
            self.backdrop.paint(&clipped, info_rect, hero_rect);
            // ★ 底栏要够实，文字才读得清。
            //   原来 alpha=96（37% 不透明），任务号/尺寸/按钮全压在一张彩图上，
            //   对比度低到「看着脏」。底栏的作用是**把信息从图里托出来**，
            //   所以它宁可挡掉一点图，也不能让字糊。
            painter.rect_filled(info_rect, 0.0, Color32::from_rgba_unmultiplied(7, 9, 8, 214));
            // 上沿一条渐隐，避免底栏和图片之间出现生硬的横切线。
            let fade_h = 26.0f32.min(info_rect.height());
            let fade_top = info_rect.top() - fade_h;
            if fade_top > hero_rect.top() {
                let steps = 8;
                for index in 0..steps {
                    let t = (index + 1) as f32 / steps as f32;
                    let top = fade_top + fade_h * index as f32 / steps as f32;
                    let bottom = fade_top + fade_h * (index + 1) as f32 / steps as f32;
                    let alpha = (t * 214.0) as u8;
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(hero_rect.left(), top),
                            egui::pos2(hero_rect.right(), bottom),
                        ),
                        0.0,
                        Color32::from_rgba_unmultiplied(7, 9, 8, alpha),
                    );
                }
            }
        } else {
            // 引导条左侧一条强调色：把"这里原本是封面位"讲清楚，不靠装饰填充。
            let bar = egui::Rect::from_min_size(
                egui::pos2(hero_rect.left() + 1.0, hero_rect.top() + 22.0),
                Vec2::new(3.0, hero_rect.height() - 44.0),
            );
            painter.rect_filled(bar, egui::CornerRadius::same(2), theme::ACCENT);
        }
        let mut open_clicked = false;
        let mut save_clicked = false;
        // ★ 两个参考实现有、我们一直缺的动作：
        //   - 复制 Prompt：调提示词时最常用，不用回生成页重打
        //   - 再次生成：同一段提示词换个种子重跑，比"回到生成页手抄一遍"省太多
        let mut copy_prompt_clicked = false;
        let mut regenerate_clicked = false;
        let mut retry_clicked = false;
        ui.allocate_ui_at_rect(hero_rect.shrink(26.0), |ui| {
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                if let Some(entry) = selected {
                    ui.horizontal(|ui| {
                        let pill = |label: &str, primary: bool| {
                            egui::Button::new(RichText::new(label).size(theme::text::CAPTION).color(theme::INK))
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_SMALL))
                                .fill(if primary { theme::ACCENT } else { Color32::from_rgba_unmultiplied(255, 255, 255, 26) })
                                .stroke(Stroke::NONE)
                        };
                        if ui.add(pill("在系统应用中打开", true)).clicked() { open_clicked = true; }
                        if ui.add(pill("另存为…", false)).clicked() { save_clicked = true; }
            if ui.add(pill("复制 Prompt", false)).clicked() { copy_prompt_clicked = true; }
            if ui.add(pill("再次生成", false)).clicked() { regenerate_clicked = true; }
                        if entry.thumbnail_loading { ui.label(RichText::new("正在加载预览…").size(theme::text::MICRO).color(theme::DIM)); }
                        if entry.texture.is_none() && !entry.thumbnail_loading && !self.gallery_loading {
                            if ui.add(pill("重试缩略图", false)).clicked() { retry_clicked = true; }
                        }
                    });
                    ui.add_space(10.0);
                    let dimensions = match (entry.item.width, entry.item.height) {
                        (Some(width), Some(height)) => format!("{width} × {height}"),
                        _ => String::from("尺寸未知"),
                    };
                    // 作品本身是主角，字只做说明：大字号给"类型"，其余降级。
                    ui.label(RichText::new(media_type_label(&entry.item.media_type)).size(theme::text::DISPLAY).color(theme::INK));
                    ui.add_space(2.0);
                    ui.label(RichText::new(format!("{dimensions}   ·   {}", gallery_created_at(&entry.item.created_at)))
                        .size(theme::text::CAPTION).color(theme::DIM));
                    ui.add_space(3.0);
                    // 内部 ID 对使用者没有意义，压到最弱一级，只用于对账。
                    ui.label(RichText::new(format!("任务 {}   资源 {}", short_id(&entry.item.job_id), short_id(&entry.item.asset_id)))
                        .size(theme::text::MICRO).color(theme::FAINT));
                    if entry.item.media_type.to_ascii_lowercase().starts_with("video/") {
                        ui.label(RichText::new("视频交由系统播放器播放").size(theme::text::MICRO).color(theme::FAINT));
                    } else if entry.item.media_type.eq_ignore_ascii_case("image/gif") {
                        ui.label(RichText::new("GIF 预览为首帧，原文件保持动画").size(theme::text::MICRO).color(theme::FAINT));
                    }
                } else {
                    let gallery_failed = self.results.get("gallery_recent").is_some_and(|result| result.tone == ERR);
                    let heading = if self.gallery_loading { "正在读取最近作品" } else if gallery_failed { "暂时无法读取最近作品" } else { "第一件作品还没有出现" };
                    let detail = if self.gallery_loading {
                        "正在向 Core 请求作品列表。"
                    } else if gallery_failed {
                        "请检查 Core 连接与作品列表响应，然后重试。"
                    } else {
                        "完成一次生成后，最新的图片、GIF 或视频会铺满这里，成为工作台的封面。"
                    };
                    // 横向一栏：左文案、右动作。纵向堆叠在低矮的引导条里会显得空。
                    let inner = hero_rect.shrink2(Vec2::new(28.0, 20.0));
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(heading).size(theme::text::TITLE).color(theme::INK));
                            ui.add_space(4.0);
                            ui.label(RichText::new(detail).size(theme::text::CAPTION).color(theme::DIM));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.gallery_loading && !gallery_failed {
                                if ui.add(egui::Button::new(RichText::new("去云端生图").size(theme::text::BODY).color(Color32::WHITE))
                                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_SMALL))
                                    .fill(theme::ACCENT)
                                    .stroke(Stroke::NONE)).clicked() {
                                    self.selected = Section::CloudImage;
                                }
                            }
                        });
                    });
                }
            });
        });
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
            // 只复制提示词本体。空提示词时不复制空串 —— 那会悄悄清掉用户剪贴板里原有内容。
            if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                if let Some(prompt) = entry.item.prompt.as_ref().filter(|p| !p.trim().is_empty()) {
                    ui.ctx().copy_text(prompt.clone());
                }
            }
        }
        if regenerate_clicked {
            // 把这条作品的提示词、模型、尺寸搬回生成页，然后真的发一次请求。
            // 不直接在这里发：用户多半想先改两个字再跑，跳过去让他看着改更合理。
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
        ui.add_space(theme::space::M);
        if !self.gallery_items.is_empty() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("最近").size(theme::text::CAPTION).color(theme::DIM));
                ui.label(RichText::new(format!("{} 件", self.gallery_items.len())).size(theme::text::MICRO).color(theme::FAINT));
            });
            ui.add_space(theme::space::S);
            egui::ScrollArea::horizontal().id_salt("gallery_recent_items").max_height(96.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let items: Vec<_> = self.gallery_items.iter().enumerate().map(|(index, entry)| {
                        (index, entry.item.media_type.clone(), entry.texture.clone())
                    }).collect();
                    let mut pick: Option<usize> = None;
                    for (index, media_type, texture) in items {
                        let selected = self.gallery_selected == index;
                        let (rect, response) = ui.allocate_exact_size(Vec2::new(104.0, 78.0), egui::Sense::click());
                        let painter = ui.painter();
                        let radius = egui::CornerRadius::same(theme::RADIUS_SMALL);
                        painter.rect_filled(rect, radius, theme::GLASS_LO);
                        if let Some(texture) = &texture {
                            let image = texture.size_vec2();
                            let target = rect.width() / rect.height();
                            let source = image.x / image.y.max(1.0);
                            let uv = if source > target {
                                let crop = target / source;
                                egui::Rect::from_min_max(egui::pos2((1.0 - crop) * 0.5, 0.0), egui::pos2((1.0 + crop) * 0.5, 1.0))
                            } else {
                                let crop = source / target;
                                egui::Rect::from_min_max(egui::pos2(0.0, (1.0 - crop) * 0.5), egui::pos2(1.0, (1.0 + crop) * 0.5))
                            };
                            // 圆角绘制：直接 painter.image 是直角，会把外框的圆角盖成尖角。
                            theme::paint_rounded_image(
                                painter,
                                texture.id(),
                                rect,
                                uv,
                                theme::RADIUS_SMALL,
                                theme::GLASS_LO,
                            );
                        } else {
                            painter.text(rect.center(), egui::Align2::CENTER_CENTER,
                                media_type_label(&media_type), egui::FontId::proportional(theme::text::MICRO), theme::FAINT);
                        }
                        painter.rect_stroke(rect, radius,
                            Stroke::new(if selected { 2.0 } else { 1.0 },
                                if selected { theme::ACCENT } else { theme::EDGE }),
                            egui::StrokeKind::Inside);
                        if response.clicked() { pick = Some(index); }
                        if response.hovered() { ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand); }
                        ui.add_space(theme::space::S);
                    }
                    if let Some(index) = pick {
                        if index != self.gallery_selected {
                            self.gallery_thumbnail_requested.clear();
                            for (entry_index, entry) in self.gallery_items.iter_mut().enumerate() {
                                if entry_index != index { entry.texture = None; entry.thumbnail_loading = false; }
                            }
                            self.gallery_selected = index;
                            self.queue_gallery_thumbnail(index);
                        }
                    }
                });
            });
        }
        ui.add_space(theme::space::L);
        ui.horizontal(|ui| {
            ui.label(RichText::new("工作区").size(theme::text::SUBTITLE).color(TEXT));
            ui.add_space(6.0);
            ui.label(RichText::new("选择一个入口继续创作").size(theme::text::MICRO).color(FAINT));
        });
        ui.add_space(theme::space::S);
        const ENTRIES: [(Section, &str, &str); 5] = [
            (Section::CloudImage, "云端生图", "生成图片或编辑参考图"),
            (Section::PromptWorkbench, "提示词工坊", "整理、解析、编译提示词"),
            (Section::ComfyUi, "本地丹房", "检查本地 ComfyUI 状态"),
            (Section::Video, "视频剪辑", "项目、时间线与导出"),
            (Section::Profiles, "渠道设置", "模型能力与凭据管理"),
        ];
        egui::ScrollArea::horizontal().id_salt("studio_entry_cards").max_height(124.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                for (index, (section, title, subtitle)) in ENTRIES.iter().enumerate() {
                    if theme::entry_card(ui, index, title, subtitle).clicked() {
                        self.go_to(*section);
                    }
                    ui.add_space(theme::space::M);
                }
            });
        });
        if !self.save_status.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new(&self.save_status).size(theme::text::MICRO).color(OK));
        }
        // 收尾状态条：把调试式的结果行收进一条细线，避免页面下方悬空。
        ui.add_space(theme::space::L);
        let (rule, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().line_segment(
            [rule.left_center(), rule.right_center()],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 16)),
        );
        ui.add_space(theme::space::S);
        ui.horizontal(|ui| {
            let dot_color = if self.core_tone == OK { theme::OK } else if self.core_tone == ERR { theme::ERR } else { theme::WARN };
            let (dot, _) = ui.allocate_exact_size(Vec2::new(7.0, 7.0), egui::Sense::hover());
            ui.painter().circle_filled(dot.center(), 2.5, dot_color);
            ui.label(RichText::new(&self.core_state).size(theme::text::MICRO).color(theme::FAINT));
            ui.add_space(10.0);
            let gallery_note = if self.gallery_loading {
                "正在同步作品".to_owned()
            } else {
                format!("{} 件作品", self.gallery_items.len())
            };
            ui.label(RichText::new(gallery_note).size(theme::text::MICRO).color(theme::FAINT));
            // 字体清单只在**缺失**时说话 —— 正常加载了哪些字体是我自己的诊断信息，
            // 摆在状态栏右侧只会让界面像调试窗口。
            if self.font_status.starts_with("未找到") {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new("中文字体缺失")
                            .size(theme::text::MICRO)
                            .color(WARN),
                    );
                });
            }
        });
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
                    self.gallery_page_cursor = None;
                    self.queue_gallery_page();
                }
                let mut favorite = self.gallery_favorite_only;
                if ui.checkbox(&mut favorite, "只看收藏").changed() {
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
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(62.0, 26.0), egui::Sense::click());
                    let radius = egui::CornerRadius::same(7);
                    let painter = ui.painter();
                    painter.rect_filled(rect, radius, if active { Color32::from_rgba_unmultiplied(46, 92, 190, 70) } else { theme::GLASS_LO });
                    painter.rect_stroke(rect, radius, Stroke::new(1.0, if active { ACCENT } else { theme::EDGE }), egui::StrokeKind::Inside);
                    painter.text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(11.5), if active { TEXT } else { MUTED });
                    if response.clicked() && !active {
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
                    // 二维 / 三维 切换
                    if ui
                        .selectable_label(self.gallery_3d, RichText::new("三维").size(11.0))
                        .clicked()
                    {
                        self.gallery_3d = !self.gallery_3d;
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
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    let label = if self.gallery_loading { "正在读取作品…" } else { "还没有作品。生成一张，它就会出现在这里。" };
                    ui.label(RichText::new(label).size(12.5).color(FAINT));
                });
                ui.add_space(60.0);
                return;
            }
            // 三维视图走另一条路：它不需要分页网格，也不需要右侧详情栏。
            if self.gallery_3d {
                self.draw_gallery_3d(ui);
                self.draw_gallery_fullscreen(ui.ctx());
                return;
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
                            let base_alpha = (206.0 + 22.0 * hover) as u8;
                            painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(26, 29, 37, base_alpha));
                            painter.rect_stroke(rect, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 18 + (26.0 * hover) as u8)), egui::StrokeKind::Inside);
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
                                painter.rect_stroke(box_rect, egui::CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, (140.0 * if checked { 1.0 } else { hover }) as u8)), egui::StrokeKind::Inside);
                                if checked {
                                    // 一个简单的对勾，两点折线。
                                    let c = box_center;
                                    painter.line_segment([egui::pos2(c.x - 4.0, c.y), egui::pos2(c.x - 1.0, c.y + 3.0)], Stroke::new(1.8, Color32::WHITE));
                                    painter.line_segment([egui::pos2(c.x - 1.0, c.y + 3.0), egui::pos2(c.x + 4.0, c.y - 3.0)], Stroke::new(1.8, Color32::WHITE));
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
                                painter.rect_stroke(rect, radius, Stroke::new(2.0, Color32::from_rgba_unmultiplied(63, 130, 240, (255.0 * sel) as u8)), egui::StrokeKind::Inside);
                            } else if hover > 0.01 {
                                painter.rect_stroke(rect, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(63, 130, 240, (130.0 * hover) as u8)), egui::StrokeKind::Inside);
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
                    self.gallery_selected = index;
                    self.queue_gallery_thumbnail(index);
                }
            }
            if open_fullscreen {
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
            return;
        };
        let texture = entry.preview.clone().or_else(|| entry.texture.clone());
        let screen = ctx.screen_rect();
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
                    let image_rect = egui::Rect::from_center_size(rect.center() + self.preview_pan, size * fit * self.preview_zoom);
                    let clipped = ui.painter().with_clip_rect(rect);
                    clipped.image(texture.id(), image_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                }
                // 顶部提示 + 关闭
                ui.painter().text(egui::pos2(rect.center().x, rect.top() + 26.0), egui::Align2::CENTER_CENTER, format!("滚轮缩放 · 拖拽平移 · Esc 关闭 · {}%", (self.preview_zoom * 100.0).round() as i32), egui::FontId::proportional(11.5), Color32::from_rgba_unmultiplied(200, 210, 225, 200));
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                // 只有点背景（不在图上）才关，避免拖图时误触
                if resp.clicked() {
                    close = true;
                }
            });
        if close {
            self.gallery_fullscreen = false;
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
    /// 交互按「一镜到底」设计：拖动 = 照片轮播 + 视角轻微跟随（最多约 7 度，不是绕行）；
    /// 点击 = 相机连续推近到那张，出详情与编辑入口。
    fn draw_gallery_3d(&mut self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let (rect, response) = ui.allocate_exact_size(
            Vec2::new(available.x, available.y.max(360.0)),
            egui::Sense::click_and_drag(),
        );
        let count = self.gallery_items.len();
        ui.painter().rect_filled(rect, egui::CornerRadius::same(12), Color32::from_rgba_unmultiplied(8, 10, 15, 255));
        if count == 0 {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "还没有作品", egui::FontId::proportional(13.0), FAINT);
            return;
        }

        // ---- 交互 ----
        if response.dragged() {
            self.gallery_carousel.drag(response.drag_delta(), count);
        } else {
            // 松手后偏转回中：画面自己站稳。
            self.gallery_carousel.settle();
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.01 {
                self.gallery_carousel.wheel(scroll, count);
            }
        }
        if response.clicked() {
            if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                let camera = self.gallery_carousel.camera(rect, count);
                let tiles = self.gallery_carousel.layout(count, crate::gallery3d::TILE_SIZE);
                let mut order: Vec<usize> = (0..tiles.len()).collect();
                order.sort_by(|&a, &b| {
                    tiles[a].depth(&camera).partial_cmp(&tiles[b].depth(&camera)).unwrap_or(std::cmp::Ordering::Equal)
                });
                let mut hit: Option<usize> = None;
                for index in order {
                    if let Some(quad) = tiles[index].screen_quad(&camera, rect) {
                        if crate::gallery3d::point_in_quad(pointer, quad) {
                            hit = Some(index);
                            break;
                        }
                    }
                }
                match hit {
                    Some(index) => {
                        self.gallery_selected = index;
                        self.gallery_carousel.focus_on(index);
                    }
                    None => self.gallery_carousel.blur(),
                }
            }
        }
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        if self.gallery_carousel.advance(dt) {
            ui.ctx().request_repaint();
        }

        // ---- 绘制 ----
        let camera = self.gallery_carousel.camera(rect, count);
        let tiles = self.gallery_carousel.layout(count, crate::gallery3d::TILE_SIZE);
        let mut order: Vec<usize> = (0..tiles.len()).collect();
        order.sort_by(|&a, &b| {
            tiles[b].depth(&camera).partial_cmp(&tiles[a].depth(&camera)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let painter = ui.painter().with_clip_rect(rect);
        for index in order {
            let Some(quad) = tiles[index].screen_quad(&camera, rect) else { continue; };
            let focused = self.gallery_carousel.focus == Some(index) && self.gallery_carousel.zoom > 0.5;
            match self.gallery_items.get(index).and_then(|e| e.texture.clone()) {
                Some(texture) => {
                    painter.add(egui::Shape::mesh(quad_mesh(texture.id(), quad)));
                }
                None => {
                    painter.add(egui::Shape::mesh(quad_mesh_solid(
                        quad,
                        Color32::from_rgba_unmultiplied(30, 36, 48, 230),
                    )));
                }
            }
            let (width, color) = if focused {
                (2.0, Color32::from_rgb(63, 130, 240))
            } else {
                (1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 30))
            };
            for pair in [(0usize, 1usize), (1, 3), (3, 2), (2, 0)] {
                painter.line_segment([quad[pair.0], quad[pair.1]], Stroke::new(width, color));
            }
            if focused {
                if let Some(entry) = self.gallery_items.get(index) {
                    let caption = entry.item.model.clone().unwrap_or_else(|| "作品".to_owned());
                    painter.text(
                        egui::pos2(quad[2].x, quad[2].y + 16.0),
                        egui::Align2::LEFT_TOP,
                        caption,
                        egui::FontId::proportional(11.0),
                        Color32::from_rgba_unmultiplied(180, 195, 215, 230),
                    );
                }
            }
        }

        // 聚焦时给详情与**编辑入口** —— 「看清之后能动手」。
        //
        //   上一版只画了一行提示词，没有按钮。而爀曦要的原话是
        //   「展示图片详细信息还有进一步编辑的选项」——「选项」是能点的东西，不是一段字。
        if let Some(index) = self.gallery_carousel.focus {
            if self.gallery_carousel.zoom > 0.6 {
                if let Some(entry) = self.gallery_items.get(index) {
                    let item = entry.item.clone();
                    // 面板贴在右侧，纵向居中；宽度随视口收窄，但至少 240。
                    let panel_w = (rect.width() * 0.26).clamp(240.0, 340.0);
                    let panel = egui::Rect::from_min_size(
                        egui::pos2(rect.right() - panel_w - 18.0, rect.top() + 56.0),
                        egui::vec2(panel_w, 268.0),
                    );
                    painter.rect_filled(panel, egui::CornerRadius::same(10), Color32::from_rgba_unmultiplied(12, 15, 22, 242));
                    painter.rect_stroke(panel, egui::CornerRadius::same(10), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 30)), egui::StrokeKind::Inside);

                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(panel.shrink(12.0))
                            .layout(egui::Layout::top_down(egui::Align::Min)),
                    );
                    let ui = &mut child;
                    ui.label(RichText::new("作品详情").size(12.0).strong().color(TEXT));
                    ui.add_space(4.0);
                    let model = item.model.clone().unwrap_or_else(|| "未知来源".to_owned());
                    ui.label(RichText::new(model).size(10.5).color(Color32::from_rgb(150, 200, 255)));
                    let size_label = match (item.width, item.height) {
                        (Some(w), Some(h)) => format!("{w}×{h}"),
                        _ => "尺寸未知".to_owned(),
                    };
                    ui.label(RichText::new(format!("{} · {}", size_label, gallery_created_at(&item.created_at))).size(9.5).color(FAINT));
                    ui.add_space(6.0);
                    let prompt = item.prompt.clone().unwrap_or_default();
                    egui::ScrollArea::vertical().id_salt("g3d_prompt").max_height(84.0).show(ui, |ui| {
                        ui.label(RichText::new(if prompt.trim().is_empty() { "（没有提示词）" } else { prompt.as_str() }).size(10.0).color(MUTED));
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.small_button("查看大图").clicked() {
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
                        // 「编辑」= 把这张当参考图，去云端生图页继续改。
                        if ui.small_button("继续编辑").clicked() && !prompt.trim().is_empty() {
                            self.image_prompt = prompt.clone();
                            self.image_model = item.model.clone().unwrap_or_default();
                            self.image_mode = ImageMode::Edit;
                            self.selected = Section::CloudImage;
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("点空白退回浏览").size(9.0).color(FAINT));
                }
            }
        }

        ui.painter().text(
            egui::pos2(rect.left() + 16.0, rect.top() + 14.0),
            egui::Align2::LEFT_TOP,
            format!("拖动翻页 · 点图放大 · 滚轮快翻 · {} 件", count),
            egui::FontId::proportional(10.5),
            Color32::from_rgba_unmultiplied(150, 160, 175, 200),
        );
    }

    /// 图库右侧详情：大图 + 元信息 + 操作。
    ///
    /// 参考实现里这块是中间的大画布，可以缩放/全屏。这里先做到「看得清 + 能动手」，
    /// 缩放留给全屏窗口去做。
    fn draw_gallery_detail(&mut self, ui: &mut egui::Ui, open_fullscreen: &mut bool) {
        theme::glass_card().show(ui, |ui| {
            let Some(entry) = self.gallery_items.get(self.gallery_selected) else {
                ui.label(RichText::new("选择一张作品查看详情").size(12.0).color(FAINT));
                return;
            };
            let item = entry.item.clone();
            let texture = entry.preview.clone().or_else(|| entry.texture.clone());
            ui.label(RichText::new("作品详情").size(13.0).strong().color(TEXT));
            ui.separator();
            // 预览区：按宽度铺满，高度按比例，最多占一半高度。
            let w = ui.available_width();
            // 高度取「剩余高度的一半」，但给上下限 —— 太小看不清，太大把按钮挤出去。
            let preview_h = (ui.available_height() * 0.5).clamp(160.0, 420.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, preview_h), egui::Sense::click());
            ui.painter().rect_filled(rect, egui::CornerRadius::same(10), Color32::from_rgba_unmultiplied(10, 12, 18, 150));
            if let Some(texture) = texture.as_ref() {
                let size = texture.size_vec2();
                let scale = ((rect.width() - 24.0) / size.x).min((rect.height() - 24.0) / size.y).max(0.01);
                let image_rect = egui::Rect::from_center_size(rect.center(), size * scale);
                let clipped = ui.painter().with_clip_rect(rect);
                clipped.image(texture.id(), image_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                ui.painter().rect_stroke(image_rect, egui::CornerRadius::same(8), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)), egui::StrokeKind::Inside);
            } else {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "预览加载中…", egui::FontId::proportional(11.5), FAINT);
            }
            if resp.clicked() {
                *open_fullscreen = true;
            }
            if resp.hovered() {
                ui.painter().rect_stroke(rect, egui::CornerRadius::same(10), Stroke::new(1.0, Color32::from_rgba_unmultiplied(63, 130, 240, 120)), egui::StrokeKind::Inside);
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
                let fav_label = if item.favorite { "取消收藏" } else { "收藏" };
                if ui.button(fav_label).clicked() {
                    self.queue(Section::Gallery, "gallery_favorite", ApiCall::GalleryFavorite { asset_id: item.asset_id.clone() });
                }
                if ui.button("删除").clicked() {
                    self.queue(Section::Gallery, "gallery_delete", ApiCall::DeleteAsset {
                        job_id: item.job_id.clone(),
                        asset_id: item.asset_id.clone(),
                    });
                }
            });
        });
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
            let size = if model.is_empty() {
                "auto".to_owned()
            } else {
                self.model_sizes.get(&model).cloned().unwrap_or_else(|| "auto".to_owned())
            };
            let request = ImageGenerationRequest {
                profile_id,
                model,
                prompt: prompt.clone(),
                size,
                quality: None,
                output_format: None,
                frame_count: None,
                frame_duration_ms: None,
                extra_body: None,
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

    /// 标记画布有改动；真正的推送由 `pump_canvas_push` 在静默 400ms 后发出。
    fn mark_canvas_dirty(&mut self) {
        self.canvas_push_due = Some(Instant::now() + Duration::from_millis(400));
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
                self.draw_cloud_image_controls(ui);
                ui.add_space(8.0);
                self.draw_generated_assets(ui);
            });
            return;
        }
        let height = ui.available_height();
        let content_width = ui.available_width();
        // 三栏宽度取自 dsh-image-gen 工作台的栅格：190–238 | 1fr | 286–340，
        // 栏与栏之间不留 gap，靠 1px 分隔线分开（见 lib/client.js:123867）。
        let rail_width = 224.0f32;
        let side_width = 320.0f32;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(rail_width, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card_show(ui, |ui| {
                    // 栏头：固定 48px 高，13px/650 —— 三栏顶边对齐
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
                    // 缩略图网格：auto-fill minmax(78px,1fr)、gap 6、正方形、只有图 —— 与工作台一致
                    let cell = 78.0f32;
                    let gap = 6.0f32;
                    let available = ui.available_width().max(cell);
                    let columns = ((available + gap) / (cell + gap)).floor().max(1.0) as usize;
                    let side = ((available - gap * (columns as f32 - 1.0)) / columns as f32).max(40.0);
                    egui::ScrollArea::vertical().max_height(ui.available_height()).show(ui, |ui| {
                        let mut index = 0usize;
                        while index < self.gallery_items.len() {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for offset in 0..columns {
                                    let i = index + offset;
                                    if i >= self.gallery_items.len() { break; }
                                    let selected = self.gallery_selected == i;
                                    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), egui::Sense::click());
                                    // 悬停抬起 + 选中环淡入：都是弹簧，缩略卡才有"活"的感觉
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
                                        // 正方形裁切：按短边取中心方区，object-fit:cover 的等价做法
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
                                    // 悬停：1px 蓝边；选中：实心蓝边 + 2px 外环（规范：不缩放、不遮罩）
                                    if sel > 0.01 {
                                        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0, Color32::from_rgba_unmultiplied(63, 130, 240, (255.0 * sel) as u8)), egui::StrokeKind::Inside);
                                        ui.painter().rect_stroke(rect.expand(2.0 + 2.0 * sel), egui::CornerRadius::same(10), Stroke::new(1.0, Color32::from_rgba_unmultiplied(63, 130, 240, (70.0 * sel) as u8)), egui::StrokeKind::Outside);
                                    } else if hov > 0.01 {
                                        ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(63, 130, 240, (120.0 * hov) as u8)), egui::StrokeKind::Inside);
                                    }
                                    if response.clicked() { chosen = Some(i); }
                                    let item = &self.gallery_items[i].item;
                                    let tooltip = match (item.width, item.height) {
                                        (Some(w), Some(h)) => format!("{} · {}×{} · {}", media_type_label(&item.media_type), w, h, gallery_created_at(&item.created_at)),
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
                            self.gallery_thumbnail_requested.clear();
                            for (entry_index, entry) in self.gallery_items.iter_mut().enumerate() {
                                if entry_index != index { entry.texture = None; entry.thumbnail_loading = false; }
                            }
                            self.gallery_selected = index;
                            self.queue_gallery_thumbnail(index);
                        }
                    }
                });
            });
            ui.add_space(8.0);
            let preview_width = (content_width - rail_width - side_width - 16.0).max(280.0);
            // 预览优先用高清纹理（1280），没有就先拿缩略图顶上并触发一次高清请求。
            let selected_entry = self.gallery_items.get(self.gallery_selected);
            let preview = selected_entry
                .and_then(|entry| entry.preview.clone().or_else(|| entry.texture.clone()));
            let preview_is_hd = selected_entry.is_some_and(|entry| entry.preview.is_some());
            if selected_entry.is_some() && !preview_is_hd {
                self.queue_gallery_preview(self.gallery_selected);
            }
            ui.allocate_ui_with_layout(Vec2::new(preview_width, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                theme::glass_card_show(ui, |ui| {
                    // 中央栏头：与左右栏同构（左标题 + 右状态）
                    ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.label(RichText::new("成品预览").size(13.0).strong().color(TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.gallery_loading {
                                ui.label(RichText::new("同步中").size(11.0).color(theme::PENDING));
                            } else if let Some(entry) = self.gallery_items.get(self.gallery_selected) {
                                ui.label(RichText::new(format!("{} · {}", media_type_label(&entry.item.media_type), gallery_created_at(&entry.item.created_at))).size(11.0).color(FAINT));
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(6.0);
                    // 画布区：比两侧深一档（规范里中央列用 bg-layer-2），图片带圆角与外投影
                    let canvas_h = (height - 96.0).max(180.0);
                    let canvas_w = ui.available_width();
                    // ★ 画布要能接住滚轮与拖拽 —— 参考实现这块有缩放/适应窗口/全屏，
                    //   我们原来只能「按容器自适应」，图看不清也没法自己放大。
                    let (canvas_rect, canvas_response) = ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::click_and_drag());
                    ui.painter().rect_filled(canvas_rect, egui::CornerRadius::same(12), Color32::from_rgba_unmultiplied(10, 12, 18, 150));
                    if let Some(texture) = preview {
                        let size = texture.size_vec2();
                        // 适应窗口的基准比例：缩放系数是「相对适应比例」的倍数，
                        // 这样 zoom=1 永远是「正好塞满」，与窗口大小无关。
                        let fit = ((canvas_rect.width() - 48.0) / size.x).min((canvas_rect.height() - 48.0) / size.y).max(0.01);
                        // 滚轮缩放：以光标为锚点，缩放前后光标下的那个点保持不动。
                        // 不做这一步的话，放大后图会「跑掉」，用户会一直在找回它。
                        if canvas_response.hovered() {
                            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.01 {
                                let old_zoom = self.preview_zoom;
                                let factor = (1.0 + scroll * 0.0018).clamp(0.9, 1.1);
                                let new_zoom = (old_zoom * factor).clamp(0.25, 8.0);
                                if (new_zoom - old_zoom).abs() > f32::EPSILON {
                                    let center = canvas_rect.center() + self.preview_pan;
                                    if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                                        // 光标相对图片中心的偏移，按缩放变化量等比调整平移。
                                        let ratio = 1.0 - new_zoom / old_zoom;
                                        self.preview_pan += (pointer - center) * ratio;
                                    }
                                    self.preview_zoom = new_zoom;
                                }
                            }
                        }
                        // 拖拽平移：只有在放大之后才有意义，适应窗口时拖了也该回到原位。
                        if canvas_response.dragged() && self.preview_zoom > 1.0 {
                            self.preview_pan += canvas_response.drag_delta();
                        }
                        let drawn = size * fit * self.preview_zoom;
                        let image_rect = egui::Rect::from_center_size(canvas_rect.center() + self.preview_pan, drawn);
                        // 投影：模拟 0 14px 45px rgba(25,35,63,.18)
                        for (spread, alpha) in [(6.0f32, 66u8), (3.0, 40), (1.0, 26)] {
                            ui.painter().rect_filled(image_rect.expand(spread), egui::CornerRadius::same(10 + spread as u8), Color32::from_rgba_unmultiplied(4, 7, 14, alpha));
                        }
                        // ★ 必须裁剪：放大后图片会超出画布，不裁就会画到左右两栏上面去。
                        let clipped = ui.painter().with_clip_rect(canvas_rect.intersect(ui.clip_rect()));
                        clipped.image(texture.id(), image_rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                        if self.preview_zoom <= 1.02 {
                            ui.painter().rect_stroke(image_rect, egui::CornerRadius::same(10), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)), egui::StrokeKind::Inside);
                        }
                        // 缩放后给一个能回到原位的出口 —— 只进不能出的缩放等于把图弄丢了。
                        if (self.preview_zoom - 1.0).abs() > 0.01 || self.preview_pan.length() > 0.5 {
                            let chip = egui::Rect::from_min_size(
                                egui::pos2(canvas_rect.right() - 96.0, canvas_rect.bottom() - 32.0),
                                Vec2::new(84.0, 24.0),
                            );
                            let resp = ui.interact(chip, ui.id().with("preview_fit"), egui::Sense::click());
                            ui.painter().rect_filled(chip, egui::CornerRadius::same(6), Color32::from_rgba_unmultiplied(18, 22, 32, 220));
                            ui.painter().text(chip.center(), egui::Align2::CENTER_CENTER, format!("适应窗口 {}%", (self.preview_zoom * 100.0).round() as i32), egui::FontId::proportional(10.5), Color32::from_rgb(200, 210, 225));
                            if resp.clicked() {
                                self.preview_zoom = 1.0;
                                self.preview_pan = egui::Vec2::ZERO;
                            }
                        }
                    } else {
                        let msg = if self.gallery_loading { "正在读取最近作品…" } else { "暂无可预览成品" };
                        ui.painter().text(canvas_rect.center(), egui::Align2::CENTER_CENTER, msg, egui::FontId::proportional(12.0), FAINT);
                    }
                    ui.add_space(8.0);
                    self.draw_generated_assets(ui);
                });
            });
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(Vec2::new(side_width, height), egui::Layout::top_down(egui::Align::Min), |ui| { self.draw_cloud_image_controls(ui); });
        });
    }

    fn draw_cloud_image_controls(&mut self, ui: &mut egui::Ui) {
        theme::glass_card().show(ui, |ui| {
        // 右栏栏头：与左栏同高（28px 内容 + 分隔线），字 13/650
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(RichText::new("生成参数").size(13.0).strong().color(TEXT));
        });
        ui.separator();
        ui.add_space(4.0);
        // 模式切换：两等分按钮（规范里 39px 高、radius 8；这里用等宽满铺）
        let full = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let btn = ((full - 6.0) * 0.5).max(60.0);
            for (mode, label) in [(ImageMode::Generate, "生成"), (ImageMode::Edit, "编辑")] {
                let active = self.image_mode == mode;
                let (rect, response) = ui.allocate_exact_size(Vec2::new(btn, 34.0), egui::Sense::click());
                let radius = egui::CornerRadius::same(8);
                let painter = ui.painter();
                painter.rect_filled(rect, radius, if active { Color32::from_rgba_unmultiplied(46, 92, 190, 70) } else { theme::GLASS_LO });
                painter.rect_stroke(rect, radius, Stroke::new(1.0, if active { ACCENT } else { theme::EDGE }), egui::StrokeKind::Inside);
                if response.hovered() && !active {
                    painter.rect_stroke(rect, radius, Stroke::new(1.0, Color32::from_rgba_unmultiplied(63, 130, 240, 110)), egui::StrokeKind::Inside);
                }
                painter.text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(12.5), if active { TEXT } else { MUTED });
                if response.clicked() { self.image_mode = mode; }
            }
        });
        ui.add_space(10.0);
        // 渠道与模型：标签在上、控件满宽（规范 11px 标签 / 36px 控件）
        ui.label(RichText::new("渠道").size(11.0).color(FAINT));
        self.profile_selector(ui, "image_profile");
        ui.add_space(8.0);
        ui.label(RichText::new("模型").size(11.0).color(FAINT));
        self.draw_image_model_selector(ui);
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = profile.models.get(&model).cloned().unwrap_or_default();
        if !caps.gif_support {
            self.gif_mode = false;
        }
        ui.add_space(12.0);
        self.draw_size_capabilities(ui, self.image_mode == ImageMode::Generate);
        // 数量：1–4 胶囊，与 dsh-image-gen 的 count 语义一致（1 时不进请求体）
        if self.image_mode == ImageMode::Generate {
            ui.add_space(10.0);
            ui.label(RichText::new("数量").size(11.0).color(FAINT));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for value in 1u8..=4 {
                    let active = self.image_count == value;
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(46.0, 28.0), egui::Sense::click());
                    let radius = egui::CornerRadius::same(7);
                    let painter = ui.painter();
                    painter.rect_filled(rect, radius, if active { Color32::from_rgba_unmultiplied(46, 92, 190, 80) } else { theme::GLASS_LO });
                    painter.rect_stroke(rect, radius, Stroke::new(1.0, if active { ACCENT } else { theme::EDGE }), egui::StrokeKind::Inside);
                    painter.text(rect.center(), egui::Align2::CENTER_CENTER, value.to_string(), egui::FontId::proportional(12.0), if active { TEXT } else { MUTED });
                    if response.clicked() {
                        self.image_count = value;
                    }
                }
            });
        }
        // 单模型 / 多模型对比。
        //
        // ★ 对比不是「一个模型出 4 张」，而是「同一句话交给 4 个模型」——
        //   前者比的是运气，后者比的是模型对这句话的理解。所以对比模式下「数量」无意义。
        if self.image_mode == ImageMode::Generate {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let full = ui.available_width();
                let btn = ((full - 6.0) * 0.5).max(60.0);
                for (mode, label) in [(false, "单模型"), (true, "多模型对比")] {
                    let active = self.compare_mode == mode;
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(btn, 30.0), egui::Sense::click());
                    let radius = egui::CornerRadius::same(7);
                    let painter = ui.painter();
                    painter.rect_filled(rect, radius, if active { Color32::from_rgba_unmultiplied(46, 92, 190, 80) } else { theme::GLASS_LO });
                    painter.rect_stroke(rect, radius, Stroke::new(1.0, if active { ACCENT } else { theme::EDGE }), egui::StrokeKind::Inside);
                    painter.text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(11.5), if active { TEXT } else { MUTED });
                    if response.clicked() && !active {
                        self.compare_mode = mode;
                    }
                }
            });
            if self.compare_mode {
                ui.add_space(8.0);
                ui.label(RichText::new("对比模型（至少两个）").size(11.0).color(FAINT));
                let candidates = self.compare_candidates();
                if candidates.is_empty() {
                    ui.label(RichText::new("还没有可用渠道 —— 先去「渠道设置」配一个。").size(11.0).color(WARN));
                } else {
                    egui::ScrollArea::vertical().id_salt("compare_models").max_height(120.0).show(ui, |ui| {
                        for (profile_id, label_text) in &candidates {
                            let picked = self.compare_targets.iter().any(|(p, _)| p == profile_id);
                            if ui.selectable_label(picked, RichText::new(label_text).size(11.0)).clicked() {
                                if picked {
                                    self.compare_targets.retain(|(p, _)| p != profile_id);
                                } else {
                                    self.compare_targets.push((profile_id.clone(), String::new()));
                                }
                            }
                        }
                    });
                    ui.label(
                        RichText::new(format!("已选 {} 个", self.compare_targets.len()))
                            .size(10.5)
                            .color(FAINT),
                    );
                }
            }
        }
        ui.add_space(12.0);
        ui.label(RichText::new("提示词").strong());
        // 同上：套深色玻璃框，输入框自身透明 —— 否则这一大片白色会是整页最扎眼的地方。
        theme::glass_sunken().inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.add_sized(
                [ui.available_width(), 120.0],
                egui::TextEdit::multiline(&mut self.image_prompt)
                    .desired_rows(6)
                    .hint_text("描述想生成或编辑的内容")
                    .background_color(Color32::TRANSPARENT)
                    .text_color(TEXT)
                    .frame(false),
            );
        });
        ui.add_space(12.0);
        if self.image_mode == ImageMode::Generate {
            // ★ 文生图也给参考图入口。
            //   参考实现的文生图同样支持最多 5 张参考图（它叫「垫图」），
            //   而我们把参考图只放在编辑模式下 —— 用户想「按这张的风格画」时无路可走。
            self.draw_reference_picker(ui);
            if !self.edit_files.is_empty() {
                ui.label(
                    RichText::new("带上参考图后会按「编辑」请求发送 —— 生成接口本身不接受参考图。")
                        .size(10.0)
                        .color(WARN),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_enabled(caps.gif_support, egui::Checkbox::new(&mut self.gif_mode, "生成 GIF 动图"));
                if self.gif_mode {
                    ui.label("帧数");
                    ui.add(egui::DragValue::new(&mut self.gif_frames).range(2..=16));
                    ui.label("单帧时长（毫秒）");
                    ui.add(
                        egui::Slider::new(&mut self.gif_duration, 20..=2000)
                            .step_by(10.0),
                    );
                }
                if self.compare_mode && self.compare_targets.len() < 2 {
                    ui.label(RichText::new("对比至少要选两个模型").size(10.5).color(WARN));
                }
                if ui.button("生成图片").clicked() {
                    // 对比模式下点的是同一个按钮，但发的是「多个模型各一次」。
                    if self.compare_mode && self.compare_targets.len() >= 2 {
                        self.launch_compare();
                        return;
                    }
                    // ★ 选了参考图就必须走「编辑」请求。
                    //   原来这里无视 edit_files 直接发 Generate —— 图被静默丢掉，
                    //   用户选中、点生成、然后发现「按这张的风格画」根本没生效。
                    //   生成接口本身不带参考图字段（后端适配器只认 ImageEditRequest），
                    //   所以这里改走编辑路径，而不是硬塞一个后端不认识的字段。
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
                        // 与 image-gen 一致：count=1 时不下发该字段
                        count: (self.image_count > 1).then_some(self.image_count),
                    };
                    self.queue(
                        Section::CloudImage,
                        "image_generate",
                        ApiCall::GenerateImage(request),
                    );
                }
            });
            // ★ 生成说明：把「点了之后会发生什么」讲清楚。
            //   原来只有一句「Core 会校验模型尺寸与 GIF 能力」—— 那是内部实现的措辞，
            //   用户读完仍不知道：多久出图？失败会怎样？图存到哪？
            ui.add_space(6.0);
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
            ui.horizontal(|ui| {
                if ui.button("编辑图片").clicked() {
                    let profile = self.active_profile();
                    let model_name = if self.image_model.is_empty() {
                        profile.model.clone()
                    } else {
                        self.image_model.clone()
                    };
                    let caps = profile.models.get(&model_name).cloned().unwrap_or_default();
                    let model = nonempty(&model_name);
                    let metadata = ImageEditMetadata {
                        profile_id: self.selected_profile_id.clone(),
                        model,
                        prompt: self.image_prompt.clone(),
                        size: Some(self.current_size(&profile, &model_name)),
                        quality: self.selected_quality(&profile, &model_name, &caps),
                        output_format: self.selected_output_format(&profile, &model_name, &caps),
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
            });
            ui.label(RichText::new("参考图会以多部分表单上传；请求结果不会显示本地路径。").small().color(MUTED));
            self.draw_result(ui, "image_edit");
        }
        });
    }

    fn draw_image_model_selector(&mut self, ui: &mut egui::Ui) {
        let profile = self.active_profile();
        let options: Vec<String> = profile.models.keys().cloned().collect();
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
                            self.image_size.clear();
                            self.image_ratio.clear();
                            self.image_tier.clear();
                            self.use_custom_size = false;
                            self.image_quality.clear();
                            self.image_format.clear();
                            self.gif_mode = false;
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
        let caps = profile.models.get(model).cloned().unwrap_or_default();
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

    /// 参考图选择区（编辑模式必用；文生图也用得上，最多 5 张）。
    ///
    /// 参考实现是一块带虚线的投放区；这里做成「可点可拖」的实心块：
    /// egui 收不到系统拖放的文件路径（要 winit 那边接），所以先把点击选文件做扎实，
    /// 拖拽入口留一个明确的文案，不假装能用。
    fn draw_reference_picker(&mut self, ui: &mut egui::Ui) {
        const MAX_REFS: usize = 5;
        ui.label(RichText::new(format!("参考图（{}/{MAX_REFS}）", self.edit_files.len())).size(11.0).color(FAINT));
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 92.0), egui::Sense::click());
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::same(8), theme::GLASS_LO);
        painter.rect_stroke(rect, egui::CornerRadius::same(8), Stroke::new(1.0, theme::EDGE), egui::StrokeKind::Inside);
        // 中间一个加号 + 文案
        let center = rect.center();
        painter.text(center - Vec2::new(0.0, 10.0), egui::Align2::CENTER_CENTER, "+", egui::FontId::proportional(20.0), Color32::from_rgba_unmultiplied(150, 165, 190, 200));
        painter.text(center + Vec2::new(0.0, 12.0), egui::Align2::CENTER_CENTER, "点击选择图片", egui::FontId::proportional(11.5), MUTED);
        painter.text(center + Vec2::new(0.0, 30.0), egui::Align2::CENTER_CENTER, "支持 JPG / PNG / WebP，最多 5 张", egui::FontId::proportional(10.0), FAINT);
        if resp.clicked() && self.edit_files.len() < MAX_REFS {
            if let Some(files) = rfd::FileDialog::new()
                .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                .pick_files()
            {
                let room = MAX_REFS.saturating_sub(self.edit_files.len());
                self.edit_files.extend(files.into_iter().take(room));
            }
        }
        if !self.edit_files.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let mut remove: Option<usize> = None;
                for (index, path) in self.edit_files.iter().enumerate() {
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("参考图");
                    let short = if name.chars().count() > 14 {
                        format!("{}…", name.chars().take(13).collect::<String>())
                    } else {
                        name.to_owned()
                    };
                    if ui.small_button(format!("{short} ×")).clicked() {
                        remove = Some(index);
                    }
                }
                if let Some(index) = remove {
                    self.edit_files.remove(index);
                }
            });
        }
    }

    fn draw_size_capabilities(&mut self, ui: &mut egui::Ui, include_gif: bool) {
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = profile.models.get(&model).cloned().unwrap_or_default();
        let table = effective_size_table(&profile, &model, &caps);
        let ratios: Vec<String> = table.keys().cloned().collect();
        if let Some(first_ratio) = ratios.first() {
            if !table.contains_key(&self.image_ratio) {
                self.image_ratio = first_ratio.clone();
            }
            let tiers = table.get(&self.image_ratio).expect("ratio selected from table");
            if !tiers.contains_key(&self.image_tier) {
                // ★ 默认档位要「落在当前比例的档位里」，不能全局写死。
                //   照 dsh-image-gen studio.ts:190-199 的判据：
                //   「全局 2K 默认在稀疏表上是错的 —— 某个比例的档位只到 1K 时，
                //    要么直接拒绝，要么在用户还没碰任何东西之前就悄悄降采样。」
                //   所以：优先 2K，其次 1K，再退该比例的最低档。
                //
                //   原来这里直接取 keys().next()。BTreeMap 按字符串序排，
                //   碰巧 1K 排在 512 前面才没出事 —— 那是巧合，不是设计。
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
        // 尺寸与清晰度按工作台的表单结构排：标签在上（11px 弱色）、控件在下（满宽），
        // 而不是把两个下拉和一个读数挤在同一行里 —— 那正是"简陋"的具体样子。
        if !ratios.is_empty() {
            let half = (ui.available_width() - 9.0) * 0.5;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                // 左列：比例
                ui.allocate_ui_with_layout(Vec2::new(half, 52.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(RichText::new("比例").size(11.0).color(FAINT));
                    ui.add_space(3.0);
                    let mut chosen_ratio = None;
                    egui::ComboBox::from_id_salt("image_ratio")
                        .width(half - 8.0)
                        .selected_text(&self.image_ratio)
                        .show_ui(ui, |ui| {
                            for ratio in &ratios {
                                if ui.selectable_label(self.image_ratio == *ratio, ratio).clicked() {
                                    chosen_ratio = Some(ratio.clone());
                                }
                            }
                        });
                    if let Some(ratio) = chosen_ratio {
                        self.image_ratio = ratio;
                        self.image_tier.clear();
                    }
                });
                // 右列：清晰度档位
                ui.allocate_ui_with_layout(Vec2::new(half, 52.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(RichText::new("清晰度").size(11.0).color(FAINT));
                    ui.add_space(3.0);
                    let tiers = table.get(&self.image_ratio).cloned().unwrap_or_default();
                    if !tiers.contains_key(&self.image_tier) {
                        self.image_tier = tiers.keys().next().cloned().unwrap_or_default();
                    }
                    // ★ 下拉里要**同时给出档位名和像素**。
                    //
                    //   只写 "2K" 用户不知道那是多少像素；只写 "2048x2048" 又丢掉了
                    //   「这是第几档」的语义（而且档位名是回落逻辑的判据，不能替换）。
                    //   两样都给，一条选项就把事情说清。
                    let tier_label = |tier: &str, table: &std::collections::BTreeMap<String, String>| -> String {
                        match table.get(tier) {
                            Some(pixels) => format!("{tier} · {pixels}"),
                            None => tier.to_owned(),
                        }
                    };
                    let mut chosen_tier = None;
                    egui::ComboBox::from_id_salt("image_tier")
                        .width(half - 8.0)
                        .selected_text(if self.image_tier.is_empty() {
                            "无规格".to_owned()
                        } else {
                            tier_label(&self.image_tier, &tiers)
                        })
                        .show_ui(ui, |ui| {
                            for (tier, pixels) in tiers.iter() {
                                let label = format!("{tier} · {pixels}");
                                if ui.selectable_label(self.image_tier == *tier, label).clicked() {
                                    chosen_tier = Some(tier.clone());
                                }
                            }
                        });
                    if let Some(tier) = chosen_tier {
                        self.image_tier = tier;
                    }
                });
            });
            if let Some(size) = table.get(&self.image_ratio).and_then(|tiers| tiers.get(&self.image_tier)) {
                self.image_size = size.clone();
            }
            // ★ 这一行要如实说明「请求的可能不等于拿到的」。
            //   实测这家中转站会把 1024x1024 变成 1254x1254、把 2048x1152 变成 2048x1153，
            //   而 512x512 更是被完全无视。不写这一句，用户会以为程序坏了。
            ui.label(RichText::new(format!("实际尺寸 {}（上游可能微调）", self.image_size)).size(10.5).monospace().color(ACCENT));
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
            if caps.supports_custom_size {
                ui.checkbox(&mut self.use_custom_size, "自定义");
            }
            if self.use_custom_size {
                ui.add(egui::DragValue::new(&mut self.custom_width).range(1..=16384).prefix("W "));
                ui.add(egui::DragValue::new(&mut self.custom_height).range(1..=16384).prefix("H "));
                ui.label(RichText::new(format!("{}x{}", self.custom_width, self.custom_height)).monospace().color(ACCENT));
            }
            // 质量与格式：同样按"标签在上、控件在下"排列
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
                    if caps.output_formats.is_empty() {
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
                if resp.changed() || resp.lost_focus() {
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
        ui.heading(RichText::new("提示词工坊").strong().color(TEXT));
        ui.label(RichText::new("词库管理、草稿处理与多格式输出分区呈现。").color(MUTED));
        ui.add_space(6.0);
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
            ui.heading(RichText::new("本地丹房").strong().color(TEXT));
            ui.label(RichText::new("本地生成工作台 · 任务预览与历史").color(MUTED));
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
                let panel_style = ui.style().clone();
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

    fn draw_video(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.heading(RichText::new("视频剪辑工作区").strong().color(TEXT));
            ui.label(RichText::new("项目与素材浏览 · 时间线编辑").color(MUTED));
            let projects = project_rows(&self.video_projects);
            let wide = ui.available_width() >= 760.0;
            let mut left_panel = |ui: &mut egui::Ui, this: &mut Self| {
                ui.label(RichText::new("项目与素材").strong().color(ACCENT));
                ui.horizontal_wrapped(|ui| { if ui.button("刷新项目").clicked() { this.queue(Section::Video, "video_projects", ApiCall::VideoProjects); } ui.add_sized([150.0, 28.0], egui::TextEdit::singleline(&mut this.new_project_name).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("输入项目名称")); if ui.button("新建项目").clicked() { this.queue(Section::Video, "video_create", ApiCall::VideoCreate(VideoProjectCreateRequest { name: this.new_project_name.clone() })); } });
                this.draw_result(ui, "video_projects"); this.draw_result(ui, "video_create");
                egui::ComboBox::from_id_salt("video_project").selected_text(projects.iter().find(|(id, _)| *id == this.selected_project_id).map(|(_, name)| name.clone()).unwrap_or_else(|| "尚未加载项目".to_owned())).show_ui(ui, |ui| { for (id, name) in &projects { if ui.selectable_label(this.selected_project_id == *id, format!("{name} · {id}")).clicked() { this.selected_project_id = id.clone(); } } });
                ui.label(RichText::new(&this.selected_project_id).monospace().color(MUTED));
                if ui.button("选择视频…").clicked() { this.video_file = rfd::FileDialog::new().add_filter("视频文件", &["mp4", "mov", "mkv", "webm", "avi", "m4v"]).pick_file(); }
                let selected_name = this.video_file.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or("尚未选择视频"); ui.label(RichText::new(selected_name).color(MUTED));
                if this.video_file.is_some() && ui.small_button("清空").clicked() { this.video_file = None; }
                let file = this.video_file.clone(); if ui.add_enabled(file.is_some() && !this.selected_project_id.is_empty(), egui::Button::new("上传并添加片段")).clicked() { if let Some(file) = file { this.queue(Section::Video, "video_upload", ApiCall::VideoUpload { file }); } }
                this.draw_result(ui, "video_upload"); this.draw_result(ui, "video_clip_attach");
            };
            let mut right_panel = |ui: &mut egui::Ui, this: &mut Self| {
                ui.label(RichText::new("时间线与片段编辑").strong().color(ACCENT)); this.draw_timeline(ui);
                // 片段 ID 单独一行：它是后面所有操作的入参，值得独占一行而不是挤在按钮之间。
                ui.horizontal_wrapped(|ui| {
                    ui.label("片段 ID");
                    ui.add_sized([160.0, 26.0], egui::TextEdit::singleline(&mut this.clip_id).background_color(theme::GLASS_LO).text_color(TEXT));
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("缩放");
                    ui.add(egui::Slider::new(&mut this.timeline_zoom, 0.5..=3.0).step_by(0.1));
                    if ui.button("应用缩放").clicked() {
                        this.queue(Section::Video, "video_edit", ApiCall::VideoEdit { project_id: this.selected_project_id.clone(), edit: VideoEdit::Zoom { scale: this.timeline_zoom } });
                    }
                });
                ui.horizontal_wrapped(|ui| { ui.label("入点（毫秒）"); ui.add(egui::DragValue::new(&mut this.trim_start_ms).speed(100.0)); ui.label("出点（毫秒）"); ui.add(egui::DragValue::new(&mut this.trim_end_ms).speed(100.0)); if ui.button("裁切片段").clicked() { this.queue(Section::Video, "video_edit", ApiCall::VideoEdit { project_id: this.selected_project_id.clone(), edit: VideoEdit::Trim { clip_id: this.clip_id.clone(), start_ms: this.trim_start_ms, end_ms: this.trim_end_ms } }); } ui.label("分割位置（毫秒）"); ui.add(egui::DragValue::new(&mut this.split_at_ms).speed(100.0)); if ui.button("分割").clicked() { this.queue(Section::Video, "video_edit", ApiCall::VideoEdit { project_id: this.selected_project_id.clone(), edit: VideoEdit::Split { clip_id: this.clip_id.clone(), at_ms: this.split_at_ms } }); } });
                ui.horizontal_wrapped(|ui| { ui.label("移动到序号"); ui.add(egui::DragValue::new(&mut this.reorder_index).range(0..=10000)); if ui.button("调整顺序").clicked() { this.queue(Section::Video, "video_edit", ApiCall::VideoEdit { project_id: this.selected_project_id.clone(), edit: VideoEdit::Reorder { clip_id: this.clip_id.clone(), to_index: this.reorder_index } }); } if ui.button("删除片段").clicked() { this.queue(Section::Video, "video_edit", ApiCall::VideoEdit { project_id: this.selected_project_id.clone(), edit: VideoEdit::Delete { clip_id: this.clip_id.clone() } }); } });
                ui.horizontal_wrapped(|ui| { egui::ComboBox::from_id_salt("video_export_format").selected_text(this.export_format.clone()).show_ui(ui, |ui| { for f in ["mp4", "webm"] { if ui.selectable_label(this.export_format == f, f).clicked() { this.export_format = f.to_owned(); } } }); if ui.button("导出").clicked() { this.queue(Section::Video, "video_export", ApiCall::VideoExport { project_id: this.selected_project_id.clone(), format: this.export_format.clone() }); } });
                this.draw_result(ui, "video_edit"); this.draw_result(ui, "video_export"); this.draw_generated_assets(ui); ui.label(RichText::new("导入使用 Core 管理的媒体引用。导出任务会在后台查询，完成后可另存到本地。").small().color(MUTED));
            };
            // ★ 两栏里每一栏都要有自己的裁剪边界。
            //   踩过：只用 ui.columns(2, ...) 时，`horizontal_wrapped` 里的固定宽度控件
            //   （130px 的输入框 + 一串按钮）不会换行，而是直接**溢出到列外** ——
            //   截图里输入框横穿到面板外、几个控件叠在一起，就是这么来的。
            //   columns 只给初始宽度，不裁剪子节点的溢出。
            if wide {
                let panel_style = ui.style().clone();
                ui.columns(2, |c| {
                    theme::glass_card().show(&mut c[0], |ui| left_panel(ui, self));
                    egui::Frame::group(&panel_style).fill(PANEL).show(&mut c[1], |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                // 把内容夹在列宽之内，别让它按内容自然伸展。
                                ui.set_max_width(ui.available_width());
                                right_panel(ui, self);
                            });
                    });
                });
            } else {
                egui::Frame::group(ui.style()).fill(PANEL).show(ui, |ui| left_panel(ui, self));
                ui.add_space(8.0);
                egui::Frame::group(ui.style()).fill(PANEL).show(ui, |ui| {
                    ui.set_max_width(ui.available_width());
                    right_panel(ui, self)
                });
            }
        });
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
                            Stroke::new(1.0, ACCENT),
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
        ui.add_space(8.0);
        ui.separator();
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
                            self.new_model_id.clear();
                            self.model_sizes.clear();
                            self.model_qualities.clear();
                            self.model_formats.clear();
                            self.model_size_tables.clear();
                            self.model_extra_bodies.clear();
                            self.invalid_model_json.clear();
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

    fn draw_profiles(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("渠道与连接设置").strong().color(TEXT));
        ui.label(RichText::new("连接配对、服务渠道和模型能力分区管理。密钥仅写入 Core，不在界面回显。").color(MUTED));
        // ★ 保存回执必须显示在**这一页**。
        //
        //   原来 `save_status` 只在首页和生成资产区渲染 —— 而「保存密钥」这个动作
        //   发生在渠道页。结果是：提示写得好好的，用户一个字也看不见，
        //   点完「保存」界面毫无反应，只能靠猜。
        //   这类问题不报错、不掉帧，只是把人晾在那儿。
        if !self.save_status.is_empty() {
            ui.add_space(4.0);
            let tone = if self.save_status.contains("失败") || self.save_status.contains("无法") {
                WARN
            } else {
                OK
            };
            ui.label(RichText::new(&self.save_status).size(theme::text::CAPTION).color(tone));
        }
        ui.add_space(6.0);
        self.draw_dsh_pairing(ui);
        self.draw_image_gen_import(ui);
        ui.horizontal_wrapped(|ui| {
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
            }
            if ui.button("新建渠道").clicked() {
                self.image_gen_import_source = None;
                // ★ id 必须每次不同。原来固定写 "new-profile"：建第二个渠道时
                // 会直接覆盖掉第一个 —— 而 openai 兼容中转站往往要配好几家。
                self.profile_draft = Profile {
                    id: next_profile_id(&self.profiles),
                    label: String::new(),
                    ..Profile::default()
                };
                self.selected_profile_id = self.profile_draft.id.clone();
                self.provider_credential.zeroize();
                self.model_sizes.clear();
                self.model_qualities.clear();
                self.model_formats.clear();
                self.model_size_tables.clear();
                self.model_extra_bodies.clear();
                self.invalid_model_json.clear();
            }
            ui.label(
                RichText::new("Core API 配对码仅供桌面端运行时使用；服务商密钥由 Core 保存。")
                    .color(MUTED),
            );
        });
        ui.add_space(10.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                // 左列用 set_width 而不是 set_min_width：min 只会「至少这么宽」，
                // 里面一行长文案就能把它撑开，右边面板的空间随之被吃掉。
                ui.set_width(220.0);
                ui.label(RichText::new("已保存渠道").strong().color(MUTED));
                ui.separator();
                // 空列表是最常见的第一次见面状态。这里必须给出下一步，
                // 否则用户看到的是一片空白，不知道"云端生图为什么不能用"。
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
                        self.profile_draft = Profile {
                            id: next_profile_id(&self.profiles),
                            ..Profile::default()
                        };
                        self.selected_profile_id = self.profile_draft.id.clone();
                        self.provider_credential.zeroize();
                    }
                }
                for profile in &self.profiles {
                    let label = if profile.label.is_empty() {
                        profile.id.clone()
                    } else {
                        format!("{}\n{}", profile.label, profile.id)
                    };
                    if ui
                        .selectable_label(self.selected_profile_id == profile.id, label)
                        .clicked()
                    {
                        self.image_gen_import_source = None;
                        self.selected_profile_id = profile.id.clone();
                        self.profile_draft = profile.clone();
                        self.provider_credential.zeroize();
                        self.image_model = profile.model.clone();
                        self.model_sizes.clear();
                        self.model_qualities.clear();
                        self.model_formats.clear();
                        self.model_size_tables.clear();
                        self.model_extra_bodies.clear();
                        self.invalid_model_json.clear();
                    }
                }
                self.draw_result(ui, "profiles");
                self.draw_result(ui, "profile_save");
            });
            ui.separator();
            ui.vertical(|ui| {
                // ★ 这里必须减掉一段安全余量。
                //   `horizontal_top` 里 `available_width()` 给的是「这一行还剩多少」，
                //   但 vertical 子容器加上 inner margin 后总会再吃掉几个像素 ——
                //   取满就会把内容推到窗口外，右边只剩一条被裁掉的窄带（实测踩过）。
                ui.set_width((ui.available_width() - 16.0).max(320.0));
                ui.label(RichText::new("渠道信息").strong().color(MUTED));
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
                        egui::TextEdit::singleline(&mut self.profile_draft.label).background_color(theme::GLASS_LO).text_color(TEXT),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("服务商");
                    // 原来这里是自由文本框：用户得自己敲 "dashscope" 这种字符串，
                    // 敲错也看不出来，而 Core 侧其实有完整的七家枚举。改成下拉，
                    // 选中顺手把该家的默认端点与模型填上，省得去翻文档。
                    let current = self.profile_draft.provider.clone();
                    let shown = provider_display_name(&current);
                    let mut chosen: Option<&str> = None;
                    egui::ComboBox::from_id_salt("profile_provider")
                        .width(320.0)
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (key, label, endpoint, model) in PROVIDER_PRESETS {
                                if ui.selectable_label(current == *key, *label).clicked() {
                                    chosen = Some(key);
                                    let _ = (endpoint, model);
                                }
                            }
                        });
                    if let Some(key) = chosen {
                        self.profile_draft.provider = key.to_owned();
                        if let Some((_, _, endpoint, model)) = PROVIDER_PRESETS.iter().find(|(k, _, _, _)| *k == key) {
                            // 只在字段还是空的时候填默认值，不覆盖用户已经改过的
                            if self.profile_draft.base_url.trim().is_empty() {
                                self.profile_draft.base_url = (*endpoint).to_owned();
                            }
                            if self.profile_draft.model.trim().is_empty() {
                                self.profile_draft.model = (*model).to_owned();
                            }
                        }
                    }
                    if !PROVIDER_PRESETS.iter().any(|(k, _, _, _)| *k == current.as_str()) {
                        ui.label(RichText::new("未识别的服务商，Core 会拒绝").size(10.5).color(WARN));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("服务地址");
                    ui.add_sized(
                        [480.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.base_url).background_color(theme::GLASS_LO).text_color(TEXT)
                            .hint_text("https://api.example/v1"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("图片模型");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.model).background_color(theme::GLASS_LO).text_color(TEXT),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("文本模型");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(
                            self.profile_draft.text_model.get_or_insert_with(String::new),
                        )
                        .background_color(Color32::TRANSPARENT)
                        .text_color(TEXT),
                    );
                });
                if self.profile_draft.text_model.as_deref() == Some("") {
                    self.profile_draft.text_model = None;
                }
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
                    .unwrap_or("未知");
                ui.horizontal(|ui| {
                    ui.label("服务商密钥");
                    ui.add_sized(
                        [320.0, 26.0],
                        egui::TextEdit::singleline(&mut self.provider_credential).background_color(theme::GLASS_LO).text_color(TEXT)
                            .password(true)
                            .hint_text("输入新密钥；Core 不会回传已保存密钥"),
                    );
                    if ui.button("保存密钥").clicked() {
                        let id = self.profile_draft.id.trim().to_owned();
                        let credential = Zeroizing::new(std::mem::take(&mut self.provider_credential));
                        if !id.is_empty() && !credential.trim().is_empty() {
                            self.queue(Section::Profiles, "provider_credential_save", ApiCall::SaveProfileCredential { id, credential });
                        }
                    }
                    if ui.add_enabled(self.profile_draft.credential_configured == Some(true), egui::Button::new("清除密钥")).clicked() {
                        let id = self.profile_draft.id.trim().to_owned();
                        if !id.is_empty() {
                            self.queue(Section::Profiles, "provider_credential_clear", ApiCall::ClearProfileCredential { id });
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(configured).color(
                        if self.profile_draft.credential_configured == Some(true) { OK } else { WARN },
                    ));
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
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [190.0, 24.0],
                                egui::Label::new(RichText::new(&model).monospace()).truncate(),
                            );
                            let sizes = self
                                .model_sizes
                                .entry(model.clone())
                                .or_insert_with(|| cap.sizes.join(", "));
                            ui.add_sized(
                                [220.0, 24.0],
                                egui::TextEdit::singleline(sizes).background_color(theme::GLASS_LO).text_color(TEXT)
                                    .hint_text("尺寸，使用逗号分隔"),
                            );
                            cap.sizes = split_list(sizes);
                            let qualities = self
                                .model_qualities
                                .entry(model.clone())
                                .or_insert_with(|| cap.qualities.join(", "));
                            ui.add_sized(
                                [150.0, 24.0],
                                egui::TextEdit::singleline(qualities).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("质量选项"),
                            );
                            cap.qualities = split_list(qualities);
                            let formats = self
                                .model_formats
                                .entry(model.clone())
                                .or_insert_with(|| cap.output_formats.join(", "));
                            ui.add_sized(
                                [140.0, 24.0],
                                egui::TextEdit::singleline(formats).background_color(theme::GLASS_LO).text_color(TEXT).hint_text("输出格式"),
                            );
                            cap.output_formats = split_list(formats);
                            ui.checkbox(&mut cap.supports_custom_size, "自定义尺寸");
                            ui.checkbox(&mut cap.gif_support, "GIF 动图");
                            ui.checkbox(&mut cap.edit_support, "编辑");
                            if ui.small_button("移除").clicked() {
                                remove.push(model.clone());
                            }
                        });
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
                        let provider = if self.profile_draft.provider == "openai-compat" {
                            None
                        } else {
                            Some(self.profile_draft.provider.clone())
                        };
                        let key = if self.provider_credential.is_empty() {
                            None
                        } else {
                            Some(self.provider_credential.to_string())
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
                        self.profile_draft
                            .models
                            .entry(self.new_model_id.trim().to_owned())
                            .or_default();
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
                        self.profile_draft.models.entry(model).or_default();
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
                let imported_endpoint_conflict = self.image_gen_import_source.is_some()
                    && self.profiles.iter().any(|saved| {
                        saved.id == self.profile_draft.id.trim()
                            && parse_image_gen_profile_url(&saved.base_url) != Some(self.profile_draft.base_url.clone())
                    });
                if imported_endpoint_conflict {
                    ui.colored_label(WARN, "同名渠道已绑定其他服务地址。请为导入草稿填写新的渠道 ID。");
                }
                if ui
                    .add_enabled(self.invalid_model_json.is_empty() && !imported_endpoint_conflict, egui::Button::new("保存渠道信息"))
                    .clicked() {
                    let id = self.profile_draft.id.trim().to_owned();
                    if !id.is_empty() {
                        let update = ProfileUpdate {
                            label: self.profile_draft.label.clone(),
                            provider: self.profile_draft.provider.clone(),
                            base_url: self.profile_draft.base_url.clone(),
                            model: self.profile_draft.model.clone(),
                            text_model: self.profile_draft.text_model.clone(),
                            models: self.profile_draft.models.clone(),
                        };
                        self.queue(
                            Section::Profiles,
                            "profile_save",
                            ApiCall::SaveProfile {
                                id,
                                profile: update,
                            },
                        );
                    }
                }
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
        ui.add_space(14.0);
        ui.separator();
        ui.label(RichText::new("已完成作品").strong().color(MUTED));
        let mut save_feedback = None;
        for asset in &self.generated_assets {
            theme::glass_sunken()
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&asset.file_name).strong());
                        ui.label(RichText::new(format!("{} · {} 字节", asset.media_type, asset.byte_len)).small().color(MUTED));
                    });
                    // ★ 参考实现的「本次结果」底下有一行元数据：模型 · 尺寸 · 时间。
                    //   我们原来只有任务 ID 和作品 ID —— 那是给人**排查问题**用的，
                    //   不是给人**看作品**用的。用户想知道的是「这是哪个模型、多大、什么时候出的」。
                    let model_note = self
                        .gallery_items
                        .iter()
                        .find(|entry| entry.item.asset_id == asset.asset_id)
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
                        .unwrap_or_else(|| format!("{} · {} 字节", asset.media_type, asset.byte_len));
                    ui.label(RichText::new(model_note).size(10.5).color(FAINT));
                    if let Some(texture) = &asset.texture {
                        ui.add(
                            egui::Image::new((texture.id(), texture.size_vec2()))
                                .max_size(Vec2::new(520.0, 420.0)),
                        );
                        if asset.is_gif {
                            ui.label(RichText::new("GIF 原文件保持完整；预览仅显示首帧。").small().color(WARN));
                        } else if asset.media_type == "image/gif" {
                            ui.label(RichText::new("媒体类型标记为 GIF，但下载内容未通过 GIF 文件签名校验。").small().color(ERR));
                        }
                    } else {
                        ui.label(RichText::new("暂不可预览，仍可另存已下载的原文件。").color(WARN));
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("另存为…").clicked() {
                            if let Some(destination) = rfd::FileDialog::new()
                                .set_file_name(&asset.file_name)
                                .save_file()
                            {
                                save_feedback = Some(match std::fs::copy(&asset.temp_path, &destination) {
                                    Ok(_) => format!("已保存到 {}", destination.display()),
                                    Err(_) => "无法保存下载的作品。".to_owned(),
                                });
                            }
                        }
                        // 参考实现的「本次结果」有一排：收藏 / 复制 / 下载 / 删除。
                        if ui.button("收藏").clicked() {
                            let key = format!("{}:{}", asset.job_id, asset.asset_id);
                            let _ = key;
                            self.queue(
                                Section::CloudImage,
                                "image_favorite",
                                ApiCall::GalleryFavorite { asset_id: asset.asset_id.clone() },
                            );
                        }
                        if ui.button("复制任务 ID").clicked() {
                            ui.ctx().copy_text(asset.asset_id.clone());
                        }
                        if ui.button("删除").clicked() {
                            self.queue(
                                Section::CloudImage,
                                "image_delete",
                                ApiCall::DeleteAsset {
                                    job_id: asset.job_id.clone(),
                                    asset_id: asset.asset_id.clone(),
                                },
                            );
                        }
                    });
                });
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
}

impl eframe::App for StudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.recheck_core_if_due();
        self.repaint_first_frame_if_pending();
        self.poll_results(ctx);
        // 画布改动防抖 400ms 后推给 Core；不放在绘制里，是因为绘制一帧可能跑好几次。
        self.pump_canvas_push();
        self.draw_top_bar(ctx);
        self.draw_navigation(ctx);
        self.draw_content(ctx);
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
}

impl Drop for StudioApp {
    fn drop(&mut self) {
        self.image_gen_import_json.zeroize();
        self.pairing_token.zeroize();
        self.provider_credential.zeroize();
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

fn provider_display_name(key: &str) -> String {
    PROVIDER_PRESETS
        .iter()
        .find(|(k, _, _, _)| *k == key)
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

fn effective_size_table(
    profile: &Profile,
    model: &str,
    caps: &api::ModelCapabilities,
) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    if !caps.size_table.is_empty() {
        return caps.size_table.clone();
    }
    // ★ 没配渠道 / 没选模型时，给一份通用档位，让「比例」「清晰度」这两行**看得见**。
    //
    //   原来这里直接返回空表，于是整个尺寸区从界面上消失 —— 用户看到的是
    //   「这个软件没有分辨率选项」，而不是「先配个渠道就有」。
    //   功能消失比功能不可用更糟：不可用至少还知道它存在。
    //   真正发请求时 Core 会按渠道能力再校验一次，这里只是让界面完整。
    if profile.id.is_empty() || model.is_empty() {
        return [
            ("1:1", "1024x1024"),
            ("3:2", "1536x1024"),
            ("2:3", "1024x1536"),
        ]
        .into_iter()
        .map(|(ratio, size)| {
            (
                ratio.to_owned(),
                [("1K".to_owned(), size.to_owned())].into_iter().collect(),
            )
        })
        .collect();
    }
    if !is_gpt_image_2(profile, model) {
        return Default::default();
    }
    [
        ("1:1", "1024x1024"),
        ("3:2", "1536x1024"),
        ("2:3", "1024x1536"),
    ]
    .into_iter()
    .map(|(ratio, size)| {
        (
            ratio.to_owned(),
            [("standard".to_owned(), size.to_owned())].into_iter().collect(),
        )
    })
    .collect()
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
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 8.0);
    style.spacing.interact_size.y = 34.0;
    style.visuals.dark_mode = true;
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = Color32::from_rgb(12, 14, 13);
    style.visuals.faint_bg_color = PANEL;
    style.visuals.widgets.noninteractive.bg_fill = PANEL;
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    // ★ 输入框底色必须是不透明的深色。原来这里是半透明 PANEL_ALT，
    // egui 的 TextEdit 会把它叠在窗口底上，某些路径下直接呈现为白底大块 ——
    // 深色界面里一块白会把整体质感毁掉。这里是"输入框底色"的唯一来源。
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(24, 27, 34);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(24, 27, 34);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    // ★ 原来这几处是偏棕黄的灰（55,55,47 / 77,63,48 / 119,86,53），
    // 和冷色玻璃放一起会显脏。改成与玻璃同色系的冷蓝灰。
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(52, 56, 66);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(64, 70, 84);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.selection.bg_fill = Color32::from_rgb(46, 92, 190);
    style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    style.visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(58, 64, 78));
    // 控件统一圆角 8、按钮内边距 —— 默认 2px 直角是"简陋"的另一个来源
    style.visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(8);
    style.visuals.widgets.open.corner_radius = egui::CornerRadius::same(8);
    style.visuals.extreme_bg_color = Color32::from_rgb(16, 18, 24);

    // ★ 输入框的**圆角与内边距**也在样式里统一，而不是每个调用点各写一遍。
    //
    //   为什么必须在这里改：全仓 36 个 TextEdit，只有 4 个显式设了透明背景。
    //   其余 32 个走默认路径 —— 而默认路径下，TextEdit 先铺 extreme_bg_color，
    //   外层 Frame 的 fill 再盖上去，某些嵌套下就呈现成一整块浅色。
    //   逐个去改是治症状；样式层统一才是治根。
    style.visuals.text_cursor.stroke = Stroke::new(1.5, Color32::from_rgb(150, 190, 255));
    style.spacing.text_edit_width = 200.0;
    ctx.set_style(style);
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
    format!("{}（错误码：{}{request_id}）", friendly_error_code(&error.code), error.code)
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
    let mut mesh = egui::Mesh::default();
    mesh.texture_id = texture;
    let uvs = [
        egui::pos2(0.0, 0.0),
        egui::pos2(1.0, 0.0),
        egui::pos2(0.0, 1.0),
        egui::pos2(1.0, 1.0),
    ];
    for (corner, uv) in q.iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex { pos: *corner, uv, color: Color32::WHITE });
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
        Command::new("cmd").args(["/C", "start", ""]).arg(path).spawn().map(|_| ())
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
            "video_create" => "新建视频项目",
            "video_upload" => "视频导入",
            "video_clip_attach" => "添加视频片段",
            "video_edit" => "时间线编辑",
            "video_export" => "视频导出",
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
        assert_eq!(table["1:1"]["standard"], "1024x1024");
        assert_eq!(table["3:2"]["standard"], "1536x1024");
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
}
