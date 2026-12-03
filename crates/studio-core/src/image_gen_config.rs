//! dsh-image-gen 的 Config 在 Rust 侧的对应物（字段名与默认值逐条对齐，便于将来导入）。
//!
//! 为什么单开一份结构、而不是往 profile 里塞：
//! DSH 的 Config 是「进程级默认值」（默认 provider / 各家 model / baseURL / 超时 / 落盘策略），
//! 而 profile 是「一组可切换的渠道凭据 + 能力表」。两者生命周期不同 ——
//! profile 可以有好几份来回切，默认值只有一份。合并会让「换 profile」顺手改掉全局超时。
//!
//! 字段名一律 camelCase：直接照搬 DSH 的 Config，将来从那边导入配置只需要一个
//! serde_json::from_value，而不是再写一层字段映射表。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use studio_api::Provider;

// ── 各家默认值：照 dsh-image-gen 0.8.5 lib/index.js:5719-5761 ──────────────
pub const DEFAULT_PROVIDER: &str = "google";
pub const DEFAULT_GOOGLE_MODEL: &str = "gemini-3.1-flash-image";
pub const DEFAULT_GOOGLE_ENDPOINT: &str =
    "https://generativelanguage.googleapis.com/v1beta/interactions";
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-image-2";
pub const DEFAULT_SEEDREAM_BASE_URL: &str = "https://ark.cn-beijing.volces.com/api/v3";
pub const DEFAULT_SEEDREAM_MODEL: &str = "doubao-seedream-5-0-260128";
pub const DEFAULT_DASHSCOPE_ENDPOINT: &str = "https://dashscope.aliyuncs.com/api/v1";
pub const DEFAULT_DASHSCOPE_MODEL: &str = "qwen-image-3.0";
pub const DEFAULT_XAI_BASE_URL: &str = "https://api.x.ai/v1";
pub const DEFAULT_XAI_MODEL: &str = "grok-imagine-image";
pub const DEFAULT_ZHIPU_BASE_URL: &str = "https://open.bigmodel.cn/api/paas/v4";
pub const DEFAULT_ZHIPU_MODEL: &str = "glm-image";
pub const DEFAULT_COMFYUI_BASE_URL: &str = "http://127.0.0.1:8188";
/// 默认工作区根目录（留空，由用户在设置或 `CREATIVE_STUDIO_WORKSPACE` 环境变量中指定）。
pub const DEFAULT_WORKSPACE_ROOT: &str = "";

pub const DEFAULT_WORKSPACE_FOLDER: &str = "dsh-image-gen";

/// ComfyUI 一次任务的默认等待上限（lib/index.js:5726）。
pub const DEFAULT_COMFYUI_TIMEOUT_MS: u64 = 300_000;
/// ComfyUI 超时下限（lib/index.js:5871 的 z.number().min(1e3)）。
pub const COMFYUI_TIMEOUT_MIN_MS: u64 = 1_000;
/// ComfyUI 超时上限：1 小时（lib/index.js:5871 的 max(36e5)）。
pub const COMFYUI_TIMEOUT_MAX_MS: u64 = 3_600_000;
/// 云端生图看门狗：DSH 工作台是 150s 硬中止（lib/index.js:27749）。
/// DSH 那边是常量，这里做成可配 —— 但默认值与它一致。
pub const DEFAULT_IMAGE_TIMEOUT_MS: u64 = 150_000;
/// 订阅通道单次调用上限（lib/index.js:5664 SUBSCRIPTION_TIMEOUT_MS = 3e5）。
pub const DEFAULT_SUBSCRIPTION_TIMEOUT_MS: u64 = 300_000;
/// 云端 AI 视频生成单次任务的默认超时上限（10 分钟）。
pub const DEFAULT_VIDEO_TIMEOUT_MS: u64 = 600_000;
/// 云端 AI 视频生成超时下限（30 秒）。
pub const VIDEO_TIMEOUT_MIN_MS: u64 = 30_000;
/// 云端 AI 视频生成超时上限（30 分钟）。
pub const VIDEO_TIMEOUT_MAX_MS: u64 = 1_800_000;
/// 本工作台自己的超时天花板：与 ComfyUI 上限取同一个数，免得三套范围互相打架。
pub const TIMEOUT_CEILING_MS: u64 = 3_600_000;
/// 超时下限。低于 1 秒必然误杀真实请求，不能当「不超时」用。
pub const TIMEOUT_FLOOR_MS: u64 = 1_000;

const fn default_video_timeout_ms() -> u64 {
    DEFAULT_VIDEO_TIMEOUT_MS
}

/// DSH 认的全部 11 个 provider slug（lib/index.js:5619-5631）。
/// 我们的 Provider 枚举只有其中 7 家 —— 其余三个订阅通道与 ComfyUI 走各自的路，
/// 这里保留全表是为了「配置能原样导入」以及按 slug 查通道 / 张数上限。
pub const DSH_PROVIDER_SLUGS: [&str; 11] = [
    "google",
    "openai",
    "openai-compat",
    "seedream",
    "dashscope",
    "xai",
    "zhipu",
    "comfyui",
    "chatgpt-sub",
    "grok-sub",
    "google-sub",
];

/// 一次请求走哪条通道 —— 决定超时取哪一个值。
///
/// 分通道而不是「一个全局超时」的理由：云端 BYOK 150s 是看门狗（超了就中止，
/// 用户能立刻重试）；订阅通道要 300s（走网页会话，慢在登录与排队）；
/// ComfyUI 是本机排队出图，300s 起步且用户可在 1000–3600000 之间自己调。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageChannel {
    Cloud,
    Subscription,
    ComfyUi,
}

impl ImageChannel {
    /// 按 DSH 的 slug 判通道。认不出返回 None（调用方该报「不支持这家」）。
    pub fn for_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "chatgpt-sub" | "grok-sub" | "google-sub" => Some(Self::Subscription),
            "comfyui" => Some(Self::ComfyUi),
            other if DSH_PROVIDER_SLUGS.contains(&other) => Some(Self::Cloud),
            _ => None,
        }
    }

    /// 本工作台真正接入的 7 家全部是云端 BYOK 通道。
    pub fn for_provider(_provider: Provider) -> Self {
        Self::Cloud
    }
}

/// 一个 ComfyUI 工作流预设（lib/index.js:5863-5867）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ComfyWorkflowPreset {
    pub name: String,
    pub json: String,
    #[serde(default)]
    pub preset_prompt: String,
}

/// dsh-image-gen 的 Config：30 个 DSH 字段 + 本工作台新增的 4 个字段。
///
/// 新增的四个都不是 DSH Config 里的东西，各自的原因写在字段注释里；
/// 除此之外字段名、类型、默认值与 DSH 一一对应。
///
/// 这里**没有也不该有密钥字段**：DSH 用 GEMINI_API_KEY / OPENAI_API_KEY /
/// ARK_API_KEY / DASHSCOPE_API_KEY / XAI_API_KEY / ZHIPUAI_API_KEY 这些
/// 凭据引用名，本工作台把密钥放系统 keyring（provider_credential），
/// 配置结构里只出现「怎么调」，不出现「拿什么调」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImageGenConfig {
    // ── DSH Config 的 30 个字段 ───────────────────────────────────────────
    /// 默认通道。本工作台的生成请求仍以 profile 为准；这里用于导入与「新建 profile 的初值」。
    pub provider: String,
    pub google_model: String,
    pub google_endpoint: String,
    // ★ URL 这几个必须显式写全大写：serde 的 camelCase 会把 base_url 变成
    //   baseUrl，而 DSH 的字段名是 openaiBaseURL —— 差一个字母，导入就对不上。
    #[serde(rename = "openaiBaseURL")]
    pub openai_base_url: String,
    pub openai_model: String,
    #[serde(rename = "openaiCompatBaseURL")]
    pub openai_compat_base_url: String,
    pub openai_compat_model: String,
    /// multipart | jsonImageUrlArray | formReferenceImages
    pub openai_compat_edit_format: String,
    pub openai_compat_edit_extra: BTreeMap<String, Value>,
    pub openai_compat_sizes: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(rename = "seedreamBaseURL")]
    pub seedream_base_url: String,
    pub seedream_model: String,
    /// png | jpeg（lib/index.js:5729）
    pub seedream_output_format: String,
    pub seedream_watermark: bool,
    /// opaque | transparent（lib/index.js:5731）
    pub seedream_background: String,
    pub dashscope_endpoint: String,
    pub dashscope_model: String,
    #[serde(rename = "xaiBaseURL")]
    pub xai_base_url: String,
    pub xai_model: String,
    #[serde(rename = "zhipuBaseURL")]
    pub zhipu_base_url: String,
    pub zhipu_model: String,
    #[serde(rename = "comfyuiBaseURL")]
    pub comfyui_base_url: String,
    pub comfyui_workflows: Vec<ComfyWorkflowPreset>,
    pub comfyui_active_workflow: String,
    pub comfyui_workflow_json: String,
    pub comfyui_workflow_name: String,
    /// ComfyUI 单次等待上限，1000–3600000（lib/index.js:5871）。
    /// ★ 未接线：ComfyUI 实际执行仍读 comfyui.json 的 timeoutMs，
    ///   那条链路由 comfy_service.rs 校验成 100–120000（本次约束不许改，
    ///   见 ComfyError::InvalidTimeout）。这里按 DSH 语义保存与规范化，
    ///   等那条链路解禁后再接同一处判断。
    pub comfyui_timeout_ms: u64,
    /// 是否把成品再写一份到工作区（默认 true，lib/index.js:5872）。
    pub save_to_workspace: bool,
    /// 工作区里的子目录；空串表示工作区根（lib/index.js:5873）。
    pub workspace_folder: String,
    /// 显示 provider 角标（界面偏好，暂未接线）。
    pub show_provider_pill: bool,

    // ── 本工作台新增的 4 个字段 ──────────────────────────────────────────
    /// ★ 工作区根路径由用户显式配置，不硬编码任意本机私有目录。
    ///   置空 = 不写工作区，只写数据目录，并在回执里如实说明。
    ///   读取顺序：本字段 → 环境变量 CREATIVE_STUDIO_WORKSPACE → 都没有就不写。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// 云端生图超时（DSH 是 150s 常量，这里可配，默认一致）。
    pub image_timeout_ms: u64,
    /// 订阅通道超时（DSH 是 300s 常量，这里可配）。本工作台暂无订阅通道，
    /// 但按 slug 判通道时它就是 chatgpt-sub / grok-sub / google-sub 的那一档。
    pub subscription_timeout_ms: u64,
    /// 云端 AI 视频生成超时（默认 10 分钟 = 600_000ms，有效范围 30_000..=1_800_000ms）。
    #[serde(default = "default_video_timeout_ms")]
    pub video_timeout_ms: u64,
}

impl Default for ImageGenConfig {
    fn default() -> Self {
        Self {
            provider: DEFAULT_PROVIDER.into(),
            google_model: DEFAULT_GOOGLE_MODEL.into(),
            google_endpoint: DEFAULT_GOOGLE_ENDPOINT.into(),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.into(),
            openai_model: DEFAULT_OPENAI_MODEL.into(),
            openai_compat_base_url: String::new(),
            openai_compat_model: String::new(),
            openai_compat_edit_format: "multipart".into(),
            openai_compat_edit_extra: BTreeMap::new(),
            openai_compat_sizes: BTreeMap::new(),
            seedream_base_url: DEFAULT_SEEDREAM_BASE_URL.into(),
            seedream_model: DEFAULT_SEEDREAM_MODEL.into(),
            seedream_output_format: "jpeg".into(),
            seedream_watermark: true,
            seedream_background: "opaque".into(),
            dashscope_endpoint: DEFAULT_DASHSCOPE_ENDPOINT.into(),
            dashscope_model: DEFAULT_DASHSCOPE_MODEL.into(),
            xai_base_url: DEFAULT_XAI_BASE_URL.into(),
            xai_model: DEFAULT_XAI_MODEL.into(),
            zhipu_base_url: DEFAULT_ZHIPU_BASE_URL.into(),
            zhipu_model: DEFAULT_ZHIPU_MODEL.into(),
            comfyui_base_url: DEFAULT_COMFYUI_BASE_URL.into(),
            comfyui_workflows: Vec::new(),
            comfyui_active_workflow: String::new(),
            comfyui_workflow_json: String::new(),
            comfyui_workflow_name: String::new(),
            comfyui_timeout_ms: DEFAULT_COMFYUI_TIMEOUT_MS,
            save_to_workspace: true,
            workspace_folder: DEFAULT_WORKSPACE_FOLDER.into(),
            show_provider_pill: false,
            workspace_root: None,
            image_timeout_ms: DEFAULT_IMAGE_TIMEOUT_MS,
            subscription_timeout_ms: DEFAULT_SUBSCRIPTION_TIMEOUT_MS,
            video_timeout_ms: DEFAULT_VIDEO_TIMEOUT_MS,
        }
    }
}

impl ImageGenConfig {
    /// 该通道用哪个超时（毫秒）。
    pub fn timeout_ms(&self, channel: ImageChannel) -> u64 {
        match channel {
            ImageChannel::Cloud => self.image_timeout_ms,
            ImageChannel::Subscription => self.subscription_timeout_ms,
            ImageChannel::ComfyUi => self.comfyui_timeout_ms,
        }
    }

    /// 实际生效的云端视频生成超时（钳制在 `30_000..=1_800_000` 毫秒；0 视为默认 600_000）。
    pub fn effective_video_timeout_ms(&self) -> u64 {
        if self.video_timeout_ms == 0 {
            DEFAULT_VIDEO_TIMEOUT_MS
        } else {
            self.video_timeout_ms
                .clamp(VIDEO_TIMEOUT_MIN_MS, VIDEO_TIMEOUT_MAX_MS)
        }
    }

    /// 按 provider slug 取超时；认不出的 slug 按云端处理（生成链路自己会报不支持）。
    pub fn timeout_ms_for_slug(&self, slug: &str) -> u64 {
        self.timeout_ms(ImageChannel::for_slug(slug).unwrap_or(ImageChannel::Cloud))
    }

    /// 规范化：把越界的值收进安全范围，并把「改了什么」如实回报。
    ///
    /// 为什么返回值里带 notes：静默改用户填的数是最坏的一种「智能」——
    /// 用户看到 1000，会以为是自己填的。notes 会随保存响应原样给出。
    ///
    /// ★ 向后兼容一条：ComfyUI 超时下限从 100 抬到 1000 时，
    ///   **旧配置里小于 1000 的值原样保留**，不静默抬到 1000。
    ///   那些值是真跑过的设置，抬上去等于替用户改了他的等待时间。
    pub fn normalize(&self) -> (Self, Vec<String>) {
        let mut normalized = self.clone();
        let mut notes = Vec::new();

        let (comfyui, note) = normalize_timeout(
            self.comfyui_timeout_ms,
            DEFAULT_COMFYUI_TIMEOUT_MS,
            "comfyuiTimeoutMs",
            true,
        );
        normalized.comfyui_timeout_ms = comfyui;
        notes.extend(note);

        let (image, note) = normalize_timeout(
            self.image_timeout_ms,
            DEFAULT_IMAGE_TIMEOUT_MS,
            "imageTimeoutMs",
            false,
        );
        normalized.image_timeout_ms = image;
        notes.extend(note);

        let (subscription, note) = normalize_timeout(
            self.subscription_timeout_ms,
            DEFAULT_SUBSCRIPTION_TIMEOUT_MS,
            "subscriptionTimeoutMs",
            false,
        );
        normalized.subscription_timeout_ms = subscription;
        notes.extend(note);

        let (video, note) = normalize_video_timeout(self.video_timeout_ms);
        normalized.video_timeout_ms = video;
        notes.extend(note);

        // 文件夹与工作区根不接受「猜」：非法就清掉对应字段，让调用方看到 null 而不是一个诡异路径。
        if validate_workspace_folder(&self.workspace_folder).is_err() {
            notes.push(format!(
                "workspaceFolder '{}' 不是工作区内的相对路径，已清空（写入工作区根）",
                self.workspace_folder
            ));
            normalized.workspace_folder = String::new();
        }
        if let Some(root) = self.workspace_root.as_deref() {
            if !root.trim().is_empty() && validate_workspace_root(root).is_err() {
                notes.push(format!(
                    "workspaceRoot '{root}' 不是绝对路径，已清空（不会写入工作区）"
                ));
                normalized.workspace_root = None;
            }
        }
        (normalized, notes)
    }

    /// 保存前的严格校验：宁可拒绝，也不要存下一份「看着像配置、用起来不是」的东西。
    pub fn validate(&self) -> Result<(), String> {
        if ImageChannel::for_slug(&self.provider).is_none() {
            return Err(format!(
                "provider '{}' 不认识；可用：{}",
                self.provider,
                DSH_PROVIDER_SLUGS.join(", ")
            ));
        }
        for (label, value) in [
            ("comfyuiTimeoutMs", self.comfyui_timeout_ms),
            ("imageTimeoutMs", self.image_timeout_ms),
            ("subscriptionTimeoutMs", self.subscription_timeout_ms),
        ] {
            if value > TIMEOUT_CEILING_MS {
                return Err(format!(
                    "{label} 不能超过 {TIMEOUT_CEILING_MS} 毫秒（1 小时）"
                ));
            }
        }
        if self.video_timeout_ms > VIDEO_TIMEOUT_MAX_MS {
            return Err(format!(
                "videoTimeoutMs 不能超过 {VIDEO_TIMEOUT_MAX_MS} 毫秒（30 分钟）"
            ));
        }
        if self.video_timeout_ms != 0 && self.video_timeout_ms < VIDEO_TIMEOUT_MIN_MS {
            return Err(format!(
                "videoTimeoutMs 不能低于 {VIDEO_TIMEOUT_MIN_MS} 毫秒（30 秒）"
            ));
        }
        if self.seedream_output_format != "png" && self.seedream_output_format != "jpeg" {
            return Err("seedreamOutputFormat 只能是 png 或 jpeg".into());
        }
        if self.seedream_background != "opaque" && self.seedream_background != "transparent" {
            return Err("seedreamBackground 只能是 opaque 或 transparent".into());
        }
        if !matches!(
            self.openai_compat_edit_format.as_str(),
            "multipart" | "jsonImageUrlArray" | "formReferenceImages"
        ) {
            return Err(
                "openaiCompatEditFormat 只能是 multipart / jsonImageUrlArray / formReferenceImages"
                    .into(),
            );
        }
        validate_workspace_folder(&self.workspace_folder)
            .map_err(|error| format!("workspaceFolder 无效：{error}"))?;
        if let Some(root) = self
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|root| !root.is_empty())
        {
            validate_workspace_root(root).map_err(|error| format!("workspaceRoot 无效：{error}"))?;
        }
        Ok(())
    }

    /// 实际生效的工作区根：显式配置优先，其次环境变量，都没有就是 None。
    ///
    /// 环境变量兜一层是因为本机有两个入口（桌面端 / DSH 插件侧），
    /// 让「这台机器的工作区在哪」不必每个入口各写一次配置。
    pub fn effective_workspace_root(&self) -> Option<PathBuf> {
        if let Some(root) = self
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|root| !root.is_empty())
        {
            return Some(PathBuf::from(root));
        }
        std::env::var_os("CREATIVE_STUDIO_WORKSPACE")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
    }
}

fn normalize_timeout(
    value: u64,
    default: u64,
    label: &str,
    allow_legacy_below_floor: bool,
) -> (u64, Option<String>) {
    if value == 0 {
        return (
            default,
            Some(format!("{label} 为 0，已改用默认值 {default}ms")),
        );
    }
    if value > TIMEOUT_CEILING_MS {
        return (
            TIMEOUT_CEILING_MS,
            Some(format!(
                "{label} {value}ms 超过上限，已收到 {TIMEOUT_CEILING_MS}ms"
            )),
        );
    }
    if value < TIMEOUT_FLOOR_MS {
        if allow_legacy_below_floor {
            return (
                value,
                Some(format!(
                    "{label} {value}ms 低于新下限 {TIMEOUT_FLOOR_MS}ms，按旧配置原样保留（向后兼容）"
                )),
            );
        }
        return (
            TIMEOUT_FLOOR_MS,
            Some(format!(
                "{label} {value}ms 低于下限，已抬到 {TIMEOUT_FLOOR_MS}ms"
            )),
        );
    }
    (value, None)
}

fn normalize_video_timeout(value: u64) -> (u64, Option<String>) {
    if value == 0 {
        return (
            DEFAULT_VIDEO_TIMEOUT_MS,
            Some(format!(
                "videoTimeoutMs 为 0，已改用默认值 {DEFAULT_VIDEO_TIMEOUT_MS}ms"
            )),
        );
    }
    if value < VIDEO_TIMEOUT_MIN_MS {
        return (
            VIDEO_TIMEOUT_MIN_MS,
            Some(format!(
                "videoTimeoutMs {value}ms 低于下限，已抬到 {VIDEO_TIMEOUT_MIN_MS}ms"
            )),
        );
    }
    if value > VIDEO_TIMEOUT_MAX_MS {
        return (
            VIDEO_TIMEOUT_MAX_MS,
            Some(format!(
                "videoTimeoutMs {value}ms 超过上限，已收到 {VIDEO_TIMEOUT_MAX_MS}ms"
            )),
        );
    }
    (value, None)
}

/// 一个请求允许带的参考图张数上限。
///
/// DSH 的真实语义是：**张数无全局上限，由各 provider 自限** —— 原来工作台里的
/// 「1–16 张」是硬编的，会把 Google 这类合法的多图请求误拒。
/// 三家自限的出处：dashscope 编辑 3 张（lib/index.js:27448）、
/// 订阅通道 5 张（lib/index.js:9309）、ComfyUI 编辑 1 张（lib/index.js:28885）。
///
/// 返回 None = 这家不设张数上限。
pub fn max_reference_images_for_slug(slug: &str) -> Option<usize> {
    match slug.trim().to_ascii_lowercase().as_str() {
        "dashscope" => Some(3),
        "comfyui" => Some(1),
        "chatgpt-sub" | "grok-sub" | "google-sub" => Some(5),
        _ => None,
    }
}

/// 本工作台已接入的 7 家版本（ComfyUI 与订阅通道不在 Provider 枚举里）。
pub fn max_reference_images(provider: Provider) -> Option<usize> {
    max_reference_images_for_slug(provider.slug())
}

/// 工作区子目录必须是「工作区内的相对路径」：绝对路径、盘符、.. 一律拒绝。
///
/// 这条不是洁癖：workspaceFolder 来自配置，而配置可能被手改或被导入；
/// 一个 C:/Windows/System32 会让生成请求往系统目录写文件。
/// 词法层判一次，解析目标目录时再判一次（见 workspace_image_dir）。
pub fn validate_workspace_folder(folder: &str) -> Result<(), String> {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err("必须是相对工作区根的路径，不能是绝对路径".into());
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err("不能包含 ..（会跑出工作区）".into()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("不能包含盘符或根目录".into());
            }
        }
    }
    Ok(())
}

pub fn validate_workspace_root(root: &str) -> Result<(), String> {
    let trimmed = root.trim();
    if trimmed.is_empty() {
        return Err("不能为空串（要关闭请把 saveToWorkspace 设为 false）".into());
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err("必须是绝对路径".into());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("不能包含 ..".into());
    }
    Ok(())
}

/// 工作区里的目标目录：root 加 folder，folder 空串即根（lib/index.js:7525-7531）。
pub fn workspace_image_dir(root: &Path, folder: &str) -> Result<PathBuf, String> {
    validate_workspace_folder(folder)?;
    let trimmed = folder.trim();
    let dir = if trimmed.is_empty() {
        root.to_path_buf()
    } else {
        root.join(trimmed)
    };
    // 词法校验之后再逐组件对齐一次：Windows 上含 . 段的路径也可能解析到根外，
    // 只看有没有 .. 不够。
    if !path_stays_inside(root, &dir) {
        return Err("目录解析后跑出了工作区根".into());
    }
    Ok(dir)
}

/// root 的组件必须与 candidate 的前缀逐个相同，且多出来的部分不许「退」到根外。
fn path_stays_inside(root: &Path, candidate: &Path) -> bool {
    let mut root_components = root.components();
    let mut candidate_components = candidate.components();
    loop {
        match (root_components.next(), candidate_components.next()) {
            (Some(left), Some(right)) => {
                if !components_equal(left, right) {
                    return false;
                }
            }
            (Some(_), None) => return false,
            (None, Some(_)) => break,
            (None, None) => return true,
        }
    }
    let mut depth: i32 = 0;
    for component in candidate_components {
        match component {
            Component::Normal(_) | Component::CurDir => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

fn components_equal(left: Component<'_>, right: Component<'_>) -> bool {
    match (left, right) {
        (Component::Normal(a), Component::Normal(b)) => {
            a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
        }
        (a, b) => a == b,
    }
}

/// 文件名照 DSH 的 image-前8位.扩展名（lib/index.js:7509-7511，正则同 7606）。
///
/// 用 asset_id 的前 8 位而不是随机数：同一份资产重复保存会落到同一个名字上，
/// 生成重试不会在工作区堆出一串 image-xxx(1).png。
pub fn workspace_image_name(asset_id: &str, media_type: &str) -> Option<String> {
    let extension = match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    let digits: String = asset_id
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .take(8)
        .collect();
    if digits.len() < 8 {
        return None;
    }
    Some(format!("image-{}.{}", digits.to_ascii_lowercase(), extension))
}

/// 把一份字节写到工作区，返回绝对路径。
///
/// 先写同目录临时文件再改名：中途失败不会在最终文件名下留半张图
/// （lib/index.js:7586-7596 同款）。
pub fn write_workspace_image(
    root: &Path,
    folder: &str,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if !file_name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err("文件名含有不安全字符".into());
    }
    let dir = workspace_image_dir(root, folder)?;
    std::fs::create_dir_all(&dir).map_err(|error| format!("创建目录失败：{error}"))?;
    let target = dir.join(file_name);
    let staging = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&staging, bytes).map_err(|error| format!("写入失败：{error}"))?;
    if let Err(error) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("改名失败：{error}"));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_match_dsh_config() {
        let config = ImageGenConfig::default();
        // 不硬编码任何本机私有工作区目录：默认必须是 None，由用户配置或环境变量提供。
        assert_eq!(config.workspace_root.as_deref(), None);
        assert_eq!(config.workspace_folder, "dsh-image-gen");
        assert_eq!(config.provider, "google");
        assert_eq!(config.google_model, "gemini-3.1-flash-image");
        assert_eq!(
            config.google_endpoint,
            "https://generativelanguage.googleapis.com/v1beta/interactions"
        );
        assert_eq!(config.openai_base_url, "https://api.openai.com/v1");
        assert_eq!(config.openai_model, "gpt-image-2");
        assert_eq!(
            config.seedream_base_url,
            "https://ark.cn-beijing.volces.com/api/v3"
        );
        assert_eq!(config.seedream_model, "doubao-seedream-5-0-260128");
        assert_eq!(config.seedream_output_format, "jpeg");
        assert!(config.seedream_watermark);
        assert_eq!(config.seedream_background, "opaque");
        assert_eq!(
            config.dashscope_endpoint,
            "https://dashscope.aliyuncs.com/api/v1"
        );
        assert_eq!(config.dashscope_model, "qwen-image-3.0");
        assert_eq!(config.xai_base_url, "https://api.x.ai/v1");
        assert_eq!(config.xai_model, "grok-imagine-image");
        assert_eq!(config.zhipu_base_url, "https://open.bigmodel.cn/api/paas/v4");
        assert_eq!(config.zhipu_model, "glm-image");
        assert_eq!(config.comfyui_timeout_ms, 300_000);
        assert!(config.save_to_workspace);
        assert_eq!(config.workspace_folder, "dsh-image-gen");
        assert_eq!(config.image_timeout_ms, 150_000);
        assert_eq!(config.subscription_timeout_ms, 300_000);
        assert_eq!(config.video_timeout_ms, 600_000);
        // 没有工作区路径可猜 —— 默认必须是 None，而不是硬编码本机目录。
        assert_eq!(config.workspace_root, None);
    }

    #[test]
    fn config_uses_camel_case_and_fills_missing_fields_with_defaults() {
        let partial = json!({
            "saveToWorkspace": false,
            "seedreamWatermark": false,
            // DSH 的原始拼法：URL 全大写。导入时这一条必须能认出来。
            "openaiBaseURL": "https://gateway.example/v1",
            "comfyuiBaseURL": "http://127.0.0.1:9999",
        });
        let config: ImageGenConfig = serde_json::from_value(partial).unwrap();
        assert!(!config.save_to_workspace);
        assert!(!config.seedream_watermark);
        // 缺的字段全部落到 DSH 默认值，而不是空串/0
        assert_eq!(config.google_model, DEFAULT_GOOGLE_MODEL);
        assert_eq!(config.comfyui_timeout_ms, DEFAULT_COMFYUI_TIMEOUT_MS);
        assert_eq!(config.video_timeout_ms, DEFAULT_VIDEO_TIMEOUT_MS);
        assert_eq!(config.openai_base_url, "https://gateway.example/v1");
        assert_eq!(config.comfyui_base_url, "http://127.0.0.1:9999");

        let encoded = serde_json::to_value(&config).unwrap();
        for key in [
            "googleModel",
            "googleEndpoint",
            "openaiBaseURL",
            "openaiCompatBaseURL",
            "seedreamBaseURL",
            "xaiBaseURL",
            "zhipuBaseURL",
            "comfyuiBaseURL",
            "openaiCompatEditFormat",
            "seedreamOutputFormat",
            "seedreamWatermark",
            "seedreamBackground",
            "dashscopeEndpoint",
            "xaiBaseURL",
            "zhipuBaseURL",
            "comfyuiTimeoutMs",
            "saveToWorkspace",
            "workspaceFolder",
            "showProviderPill",
            "imageTimeoutMs",
            "subscriptionTimeoutMs",
            "videoTimeoutMs",
        ] {
            assert!(encoded.get(key).is_some(), "missing camelCase key {key}");
        }
        // 未配置工作区时不该序列化出一个 null 字段（导入时更干净）
        assert!(encoded.get("workspaceRoot").is_none());
    }

    #[test]
    fn config_carries_no_credential_fields() {
        let encoded = serde_json::to_value(ImageGenConfig::default()).unwrap();
        let object = encoded.as_object().unwrap();
        for key in object.keys() {
            let lowered = key.to_ascii_lowercase();
            for forbidden in ["key", "secret", "token", "password", "credential"] {
                assert!(
                    !lowered.contains(forbidden),
                    "配置里不该出现凭据字段：{key}"
                );
            }
        }
        // 30 个 DSH 字段 + 3 个始终序列化的本工作台超时字段（workspaceRoot 默认 None 不序列化）。
        assert_eq!(object.len(), 33);
    }

    #[test]
    fn video_timeout_clamps_and_validates_within_bounds_with_legacy_compat() {
        // 旧配置缺少 videoTimeoutMs 字段时自动补默认 600_000ms（10 分钟）
        let legacy: ImageGenConfig = serde_json::from_value(json!({
            "provider": "openai",
            "imageTimeoutMs": 150000
        }))
        .unwrap();
        assert_eq!(legacy.video_timeout_ms, 600_000);
        assert_eq!(legacy.effective_video_timeout_ms(), 600_000);
        assert!(legacy.validate().is_ok());

        // normalize 钳制测试：0 -> 默认值；< 30_000 -> 30_000；> 1_800_000 -> 1_800_000
        let mut config = ImageGenConfig::default();
        config.video_timeout_ms = 0;
        let (normalized, notes) = config.normalize();
        assert_eq!(normalized.video_timeout_ms, DEFAULT_VIDEO_TIMEOUT_MS);
        assert_eq!(notes.len(), 1);

        config.video_timeout_ms = 5_000;
        assert!(config.validate().is_err());
        let (normalized, notes) = config.normalize();
        assert_eq!(normalized.video_timeout_ms, VIDEO_TIMEOUT_MIN_MS);
        assert!(notes[0].contains("低于下限"));
        assert_eq!(config.effective_video_timeout_ms(), VIDEO_TIMEOUT_MIN_MS);

        config.video_timeout_ms = 3_000_000;
        assert!(config.validate().is_err());
        let (normalized, notes) = config.normalize();
        assert_eq!(normalized.video_timeout_ms, VIDEO_TIMEOUT_MAX_MS);
        assert!(notes[0].contains("超过上限"));
        assert_eq!(config.effective_video_timeout_ms(), VIDEO_TIMEOUT_MAX_MS);

        // 合法上下边界均放行且无修正说明
        for valid in [VIDEO_TIMEOUT_MIN_MS, DEFAULT_VIDEO_TIMEOUT_MS, VIDEO_TIMEOUT_MAX_MS] {
            config.video_timeout_ms = valid;
            assert!(config.validate().is_ok());
            let (normalized, notes) = config.normalize();
            assert_eq!(normalized.video_timeout_ms, valid);
            assert!(notes.is_empty(), "合法值 {valid} 不应产生修正 note：{notes:?}");
        }
    }

    #[test]
    fn comfyui_timeout_keeps_legacy_small_values_and_clamps_only_above_max() {
        let mut config = ImageGenConfig::default();

        config.comfyui_timeout_ms = 2_500;
        assert_eq!(config.normalize().0.comfyui_timeout_ms, 2_500);

        // 旧配置里的 500ms 在旧范围（100–120000）里合法：不许静默抬成 1000
        config.comfyui_timeout_ms = 500;
        let (normalized, notes) = config.normalize();
        assert_eq!(normalized.comfyui_timeout_ms, 500);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("向后兼容"));

        config.comfyui_timeout_ms = 9_999_999;
        let (normalized, notes) = config.normalize();
        assert_eq!(normalized.comfyui_timeout_ms, 3_600_000);
        assert!(notes[0].contains("超过上限"));

        config.comfyui_timeout_ms = 0;
        assert_eq!(
            config.normalize().0.comfyui_timeout_ms,
            DEFAULT_COMFYUI_TIMEOUT_MS
        );
    }

    #[test]
    fn channel_timeouts_follow_dsh_values() {
        let config = ImageGenConfig::default();
        assert_eq!(config.timeout_ms(ImageChannel::Cloud), 150_000);
        assert_eq!(config.timeout_ms(ImageChannel::Subscription), 300_000);
        assert_eq!(config.timeout_ms(ImageChannel::ComfyUi), 300_000);
        // 七家 BYOK 全走云端那一档
        for provider in Provider::ALL {
            assert_eq!(ImageChannel::for_provider(provider), ImageChannel::Cloud);
            assert_eq!(config.timeout_ms_for_slug(provider.slug()), 150_000);
        }
        assert_eq!(
            ImageChannel::for_slug("google-sub"),
            Some(ImageChannel::Subscription)
        );
        assert_eq!(ImageChannel::for_slug("comfyui"), Some(ImageChannel::ComfyUi));
        assert_eq!(ImageChannel::for_slug("nope"), None);
    }

    #[test]
    fn reference_image_limits_are_per_provider() {
        assert_eq!(max_reference_images(Provider::DashScope), Some(3));
        for provider in [
            Provider::Google,
            Provider::OpenAi,
            Provider::OpenAiCompat,
            Provider::Seedream,
            Provider::Xai,
            Provider::Zhipu,
        ] {
            assert_eq!(max_reference_images(provider), None, "{provider:?}");
        }
        assert_eq!(max_reference_images_for_slug("comfyui"), Some(1));
        assert_eq!(max_reference_images_for_slug("grok-sub"), Some(5));
    }

    #[test]
    fn workspace_folder_rejects_escape_attempts() {
        assert!(validate_workspace_folder("dsh-image-gen").is_ok());
        assert!(validate_workspace_folder("nested/deeper").is_ok());
        assert!(validate_workspace_folder("").is_ok());
        assert!(validate_workspace_folder("..").is_err());
        assert!(validate_workspace_folder("a/../../b").is_err());
        assert!(validate_workspace_folder("C:/Windows").is_err());
        assert!(validate_workspace_folder("/etc").is_err());
        assert!(validate_workspace_root("relative/path").is_err());
        assert!(validate_workspace_root("C:/Users/public/studio").is_ok());
    }

    #[test]
    fn workspace_target_stays_inside_root() {
        let root = Path::new("C:/work/studio");
        let dir = workspace_image_dir(root, "dsh-image-gen").unwrap();
        assert_eq!(dir, root.join("dsh-image-gen"));
        // 空串 = 工作区根（DSH 语义）
        assert_eq!(workspace_image_dir(root, "  ").unwrap(), root);
        assert!(workspace_image_dir(root, "../outside").is_err());
    }

    #[test]
    fn workspace_file_names_match_dsh_pattern() {
        assert_eq!(
            workspace_image_name("1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d", "image/png").as_deref(),
            Some("image-1a2b3c4d.png")
        );
        assert_eq!(
            workspace_image_name("ABCDEF01-0000-0000-0000-000000000000", "image/webp").as_deref(),
            Some("image-abcdef01.webp")
        );
        assert_eq!(workspace_image_name("short", "image/png"), None);
        assert_eq!(workspace_image_name("1a2b3c4d", "image/avif"), None);
    }

    #[test]
    fn write_workspace_image_lands_in_folder_and_leaves_no_temp_file() {
        let root = std::env::temp_dir().join(format!("studio-ws-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path =
            write_workspace_image(&root, "dsh-image-gen", "image-1a2b3c4d.png", b"bytes").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
        let entries: Vec<_> = std::fs::read_dir(root.join("dsh-image-gen"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["image-1a2b3c4d.png".to_string()]);
        // 失败路径必须报错而不是 panic
        assert!(write_workspace_image(&root, "../escape", "x.png", b"bytes").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
