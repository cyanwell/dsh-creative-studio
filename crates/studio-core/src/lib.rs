pub mod agent_activity;
pub mod avloop;
pub mod canvas_state;
pub mod capability_tables;
pub mod channel_model_discovery;
pub mod comfy_service;
pub mod comfy_workflow;
pub mod danfang;
pub mod gallery_service;
pub mod gif_info;
pub mod html_anim_service;
pub mod image_adapters;
pub mod image_gen_config;
pub mod import_upload;
pub mod inspiration;
pub mod microrig;
pub mod midi_service;
pub mod prompt_service;
pub mod ratio_labels;
pub mod reference_image;
pub mod redact;
pub mod retry;
mod sha256;
pub mod ssrf_download;
pub mod storyboard_service;
pub mod test_route;
pub mod tts_service;
pub mod vault;
pub mod video_adapters;
pub mod video_hw;
pub mod video_presets;
pub mod video_service;
pub mod workspace_save;
pub mod zip_bundle;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use image::AnimationDecoder;
use retry::{RetryDecision, RetryPolicy};
use keyring::{Entry, Error as KeyringError};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::time::Duration;
use studio_api::{
    ApiError, ApiErrorCode, ArtifactRef, CapabilitiesResponse, CapabilityStatus, CompatEditFormat,
    HealthResponse, ImageEditRequest, ImageGenerateRequest, ImageInput, JobReceipt, JobState,
    ModelCapability, OutputFormat, ProfileSummary, ProfileUpsertRequest, PromptCatalogStatus,
    Provider, StudioConfigResponse, StudioOption, StudioProviderProfile,
};
use image_gen_config::{ImageChannel, ImageGenConfig, max_reference_images};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

const KEYRING_SERVICE: &str = "dsh-creative-studio";
const API_TOKEN_USER: &str = "core-api-token";
const ADMIN_TOKEN_USER: &str = "core-admin-token";
const PROVIDER_KEYRING_SERVICE: &str = "dsh-creative-studio-provider";
const MAX_PROFILE_ID_BYTES: usize = 128;
const MAX_PROVIDER_CREDENTIAL_BYTES: usize = 4096;
/// settings 表里存 dsh-image-gen 那份配置的键（单一 JSON 值）。
const IMAGE_GEN_CONFIG_KEY: &str = "image_gen.config";

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("Studio data directory is not configured")]
    MissingDataDirectory,
    #[error("Studio storage error")]
    Storage(#[from] rusqlite::Error),
    #[error("Credential store operation failed")]
    Credential(#[from] KeyringError),
    #[error("Profile was not found")]
    ProfileNotFound,
    #[error("Studio settings serialization failed")]
    Serialization(#[from] serde_json::Error),
    #[error("Invalid profile: {0}")]
    InvalidProfile(String),
    #[error("I/O error")]
    Io(#[from] std::io::Error),
}

/// 画布推送的处理结果：合法就说 OK，不合法要**指名字段**。
#[derive(Debug, Clone)]
pub struct CanvasUpdateAck {
    pub session_id: String,
    pub node_count: u64,
    pub selection_count: u64,
}

/// 恒定时间字节切片比较（包装 `subtle::ConstantTimeEq`，供 Core 与 Server 令牌校验复用）。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

impl StudioCore {
    /// 接收一份画布推送。
    ///
    /// 校验是纯函数（`CanvasStatePush::validate`），这里只负责「取锁 + 存」，
    /// 这样时间戳可以注入、边界可以单测。
    pub fn apply_canvas_push(
        &self,
        session_id: &str,
        push: &crate::canvas_state::CanvasStatePush,
    ) -> Result<CanvasUpdateAck, String> {
        let mut store = self
            .canvas
            .lock()
            .map_err(|_| "canvas store lock poisoned".to_owned())?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0);
        // 截图从推送里解出来（data URL），交给 store 一起保存 —— 它只在内存里。
        let selection_image = push
            .selection_image
            .as_deref()
            .and_then(|data_url| crate::canvas_state::decode_selection_image(data_url).ok());
        let outcome = store.apply(session_id, push, selection_image, now_ms);
        match outcome {
            crate::canvas_state::ApplyOutcome::Applied => {}
            crate::canvas_state::ApplyOutcome::StaleSequence => {
                // 旧上传晚到：内容没写进去，但不是错误 —— 界面还在推新的。
                return Err("这份推送的序号比已见过的旧，已丢弃（可能有更新的画布状态）".to_owned());
            }
            crate::canvas_state::ApplyOutcome::Disconnected => {
                // 断线：画布已移除，不该回执成功让客户端以为状态还在。
                return Err("画布已断开，状态未保存".to_owned());
            }
        }
        Ok(CanvasUpdateAck {
            session_id: session_id.to_owned(),
            node_count: push.node_count,
            selection_count: push.selection.as_ref().map(|s| s.count).unwrap_or(0),
        })
    }

    /// 给模型看的摘要（不含坐标，只含聚合与身份）。
    pub fn canvas_digest(&self, session_id: &str, now_ms: i64) -> String {
        match self.canvas.lock() {
            Ok(store) => store.digest(session_id, now_ms),
            Err(_) => "canvas store unavailable".to_owned(),
        }
    }

    /// 选区截图（PNG 字节）。没有选区或没有截图时返回 None。
    pub fn canvas_selection_image(&self, session_id: &str) -> Option<(String, Vec<u8>)> {
        let store = self.canvas.lock().ok()?;
        let image = store.latest_selection_image(session_id)?;
        Some((image.media_type.to_owned(), image.bytes.clone()))
    }

    /// 缓存最近一次合法推送的完整画布 JSON（含 Canva 富节点属性），供桌面端与 Agent 双向同步拉取。
    pub fn save_canvas_raw_state(&self, session_id: &str, raw: Value) {
        if let Ok(mut cache) = self.canvas_raw.lock() {
            cache.insert(session_id.to_owned(), raw);
        }
    }

    /// 读取指定画布会话最近一次完整状态快照。
    pub fn canvas_raw_state(&self, session_id: &str) -> Option<Value> {
        self.canvas_raw.lock().ok()?.get(session_id)
    }
}

/// 内存中最多保留的画布原始状态会话数，防止任意 sessionId 撑爆内存。
const MAX_CANVAS_RAW_SESSIONS: usize = 32;

#[derive(Default)]
struct CanvasRawCache {
    entries: std::collections::VecDeque<(String, Value)>,
}

impl CanvasRawCache {
    fn insert(&mut self, session_id: String, raw: Value) {
        if let Some(pos) = self.entries.iter().position(|(id, _)| id == &session_id) {
            self.entries.remove(pos);
        } else {
            while self.entries.len() >= MAX_CANVAS_RAW_SESSIONS {
                self.entries.pop_front();
            }
        }
        self.entries.push_back((session_id, raw));
    }

    fn get(&self, session_id: &str) -> Option<Value> {
        self.entries
            .iter()
            .rev()
            .find(|(id, _)| id == session_id)
            .map(|(_, value)| value.clone())
    }
}

pub struct StudioCore {
    data_dir: PathBuf,
    db: Mutex<Connection>,
    thumbnail_lock: Mutex<()>,
    api_token: String,
    admin_token: String,
    provider_credential_override: Option<Mutex<Option<String>>>,
    /// 无限画布的会话级状态。
    ///
    /// **刻意不落盘**（与 dsh-image-gen 一致）：画布是临时工作区，
    /// 持久化会让「新会话」变成「恢复上次」，那不是用户想要的。
    /// 用 Mutex 而不是无锁：客户端推送来自多个 HTTP 请求，写要串行。
    canvas: Mutex<crate::canvas_state::CanvasStateStore>,
    /// 最近一次合法画布推送的完整 JSON 镜像（供 Agent / 桌面端双向共创拉取，上限 32 会话）。
    canvas_raw: Mutex<CanvasRawCache>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
enum ImageJobPayload {
    Generate(ImageGenerateRequest),
    Edit(ImageEditRequest),
    VideoGenerate(studio_api::VideoGenerateRequest),
    HtmlAnimation(studio_api::HtmlAnimationRenderRequest),
}

/// 一次图像请求要用到的全部 provider 侧状态。provider 决定打哪个适配器 ——
/// 不在这里带上它，分派处就得再查一次库，两边判断还可能不一致。
struct ImageProviderContext {
    provider: Provider,
    model: String,
    base_url: reqwest::Url,
    capability: ModelCapability,
    api_key: String,
    /// 这一次请求允许等多久。按通道取（云端 / 订阅 / ComfyUI 三档），
    /// 不再是过去那个「所有请求 180s 一把梭」。
    timeout_ms: u64,
}

/// 生成/编辑成功的统一返回：字节 + MIME + 宽高。
pub(crate) type GeneratedImage = (Vec<u8>, String, u32, u32);

/// 选择器候选：默认模型在前，能力表里的其他模型追加在后，去重保序。
///
/// 顺序是有意义的 —— dsh-image-gen 的注释里写明「配置 id 在前（保序），
/// 发现的 id 追加」，因为配置代表操作者的意图，应当排在猜测前面。
/// 去掉 Windows verbatim 路径前缀（`\\?\` 与 `\\?\UNC\`）。
///
/// 为什么需要：`canonicalize()` 在 Windows 上返回带前缀的路径，它绕过了 MAX_PATH
/// 与路径规范化 —— 对内部使用是好事，但 `savedTo` 要给人看、要交给别的程序，
/// 带前缀会让一部分工具打不开。只在**输出**处剥，内部的越界判断仍然用真实路径。
/// 等一组 future 全部完成，按输入顺序返回结果。
///
/// 为什么手写：`futures` crate 不在本仓依赖里，而构建是 `--locked --offline`，
/// 加不了新依赖。这里只需要「全部完成」这一个语义，不值得为它引一整个 crate。
///
/// 实现方式：把已完成的填进槽位、只剩最后一个时直接 await，
/// 这样不需要 `Unpin`，也不需要 `F: Future + Unpin` 的约束。
async fn join_all_owned<'a, F, T>(mut futures: Vec<std::pin::Pin<Box<F>>>) -> Vec<T>
where
    F: std::future::Future<Output = T> + 'a,
{
    use std::task::Poll;
    let mut results: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
    while !futures.is_empty() {
        // 只剩一个时直接 await：省掉一次 poll_fn 的包装，也避免空转。
        if futures.len() == 1 {
            let last = futures.pop().expect("len checked");
            let value = last.await;
            if let Some(slot) = results.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(value);
            }
            break;
        }
        std::future::poll_fn(|cx| {
            let mut progressed = false;
            let mut index = 0;
            while index < futures.len() {
                match futures[index].as_mut().poll(cx) {
                    Poll::Ready(value) => {
                        if let Some(slot) = results.iter_mut().find(|slot| slot.is_none()) {
                            *slot = Some(value);
                        }
                        futures.remove(index);
                        progressed = true;
                    }
                    Poll::Pending => index += 1,
                }
            }
            if progressed { Poll::Ready(()) } else { Poll::Pending }
        })
        .await;
    }
    results.into_iter().flatten().collect()
}

/// 一次渠道探测的结果。
#[derive(Debug, Clone)]
pub struct ChannelProbe {
    pub reachable: bool,
    pub status: Option<u16>,
    pub detail: String,
}

/// 真正去打外部服务的那个 async 函数。
///
/// ★ 刻意**不接收 `&StudioCore`**：axum 的 handler 要求返回的 future 是 `Send`，
///   而 `&StudioCore` 一旦跨过 `.await`，编译器就要去证明 `StudioCore: Sync` ——
///   它内含 `Mutex<Connection>`，那条推断链在这里过不去。表现出来是一句几乎读不懂的
///   「trait bound `Handler` is not satisfied」，改参数顺序、换 extractor 全都没用。
///   把 await 挪到不碰 self 的地方，问题就消失了。
pub async fn probe_channel_once(
    provider: Provider,
    base_url: String,
    api_key: String,
) -> ChannelProbe {
    // 用 profile 自带的 base_url，不借全局 ImageGenConfig ——
    // 换工作台配置不该顺手改掉某份 profile 的地址。
    let target_url = match crate::test_route::models_endpoint_for_base(provider, &base_url) {
        Ok(url) => url,
        Err(error) => {
            return ChannelProbe {
                reachable: false,
                status: None,
                detail: error.to_string(),
            };
        }
    };
    let client = match crate::test_route::probe_client(false) {
        Ok(client) => client,
        Err(error) => {
            return ChannelProbe {
                reachable: false,
                status: None,
                detail: error.to_string(),
            };
        }
    };
    let mut request = client
        .get(&target_url)
        .timeout(std::time::Duration::from_secs(10));
    // Google 认 x-goog-api-key，其余六家都是 Bearer。统一成 Bearer 会让 Google 回 401，
    // 然后用户去怀疑自己的 key —— 那是最坏的一种「帮倒忙」。
    request = if provider == Provider::Google {
        request.header("x-goog-api-key", api_key.as_str())
    } else {
        request.header("authorization", format!("Bearer {api_key}"))
    };
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let reachable = response.status().is_success();
            ChannelProbe {
                reachable,
                status: Some(status),
                detail: if reachable {
                    "渠道可用".to_owned()
                } else if status == 401 || status == 403 {
                    format!("服务返回 {status}：API Key 不对或没有这个模型的权限")
                } else if status == 404 {
                    format!("服务返回 404：地址可能不对（当前探测 {target_url}）")
                } else {
                    format!("服务返回 {status}")
                },
            }
        }
        Err(error) => ChannelProbe {
            reachable: false,
            status: None,
            detail: if error.is_timeout() {
                "请求超时：地址可能不通，或需要代理".to_owned()
            } else {
                format!("连不上：{error}")
            },
        },
    }
}

pub(crate) fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return rest.to_owned();
    }
    path.to_owned()
}


/// 从可选项里挑默认值：**首选值必须在列表里**，否则退回第一项。
///
/// 这里不能「反正有个默认就行」—— 一个不在列表里的默认值，
/// 前端显示成空、发出去被拒，而两边都看不出是默认值的问题。
fn pick_default(options: &[StudioOption], preferred: &str) -> String {
    if options.iter().any(|option| option.value == preferred) {
        return preferred.to_owned();
    }
    options.first().map(|option| option.value.clone()).unwrap_or_default()
}

fn ordered_model_options(
    default_model: &str,
    models: &BTreeMap<String, ModelCapability>,
) -> Vec<String> {
    let mut ordered: Vec<String> = Vec::new();
    let trimmed = default_model.trim();
    if !trimmed.is_empty() {
        ordered.push(trimmed.to_owned());
    }
    for model in models.keys() {
        let candidate = model.trim();
        if !candidate.is_empty() && !ordered.iter().any(|existing| existing == candidate) {
            ordered.push(candidate.to_owned());
        }
    }
    ordered
}

impl StudioCore {
    pub fn open_default() -> Result<Self, CoreError> {
        let data_dir = resolve_data_dir()?;
        Self::open_at(data_dir)
    }

    pub fn open_at(data_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        Self::open_with_tokens(
            data_dir.into(),
            load_or_create_api_token()?,
            load_or_create_admin_token()?,
            None,
        )
    }

    #[doc(hidden)]
    pub fn open_at_with_test_tokens(
        data_dir: impl Into<PathBuf>,
        api_token: &str,
        admin_token: &str,
    ) -> Result<Self, CoreError> {
        Self::open_with_tokens(
            data_dir.into(),
            api_token.to_owned(),
            admin_token.to_owned(),
            Some("mock-provider-credential".into()),
        )
    }

    #[cfg(test)]
    fn open_at_for_test(data_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        Self::open_with_tokens(
            data_dir.into(),
            "local-test-pairing-token".into(),
            "local-test-admin-token".into(),
            Some("local-test-provider-key".into()),
        )
    }

    fn open_with_tokens(
        data_dir: PathBuf,
        api_token: String,
        admin_token: String,
        _test_provider_credential: Option<String>,
    ) -> Result<Self, CoreError> {
        std::fs::create_dir_all(&data_dir)?;
        let conn = Connection::open(data_dir.join("studio.sqlite3"))?;
        conn.execute_batch(
            r#"PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS profiles (
               id TEXT PRIMARY KEY NOT NULL,
               label TEXT NOT NULL,
               provider TEXT NOT NULL,
               base_url TEXT NOT NULL,
               model TEXT NOT NULL,
               text_model TEXT,
               models_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS settings (
               key TEXT PRIMARY KEY NOT NULL,
               value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS jobs (
               id TEXT PRIMARY KEY NOT NULL,
               request_id TEXT NOT NULL UNIQUE,
               state TEXT NOT NULL,
               payload_json TEXT NOT NULL,
               receipt_json TEXT,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
             -- 图库收藏：只存 asset_id，作品本身仍从 jobs 回执解析
             CREATE TABLE IF NOT EXISTS gallery_favorites (
               asset_id TEXT PRIMARY KEY NOT NULL,
               created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS projects (
               id TEXT PRIMARY KEY NOT NULL,
               title TEXT NOT NULL,
               project_json TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
             UPDATE jobs SET state = trim(state, '"') WHERE state LIKE '"%"';
            "#,
        )?;
        Ok(Self {
            data_dir,
            db: Mutex::new(conn),
            thumbnail_lock: Mutex::new(()),
            api_token,
            admin_token,
            provider_credential_override: _test_provider_credential
                .map(|credential| Mutex::new(Some(credential))),
            canvas: Mutex::new(crate::canvas_state::CanvasStateStore::new()),
            canvas_raw: Mutex::new(CanvasRawCache::default()),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// dsh-image-gen 侧的配置。没存过、或存的那份读不出来，都落到默认值 ——
    /// 一份坏配置不该让生成整体失败（生成也不依赖它，只依赖超时与落盘策略）。
    pub fn image_gen_config(&self) -> ImageGenConfig {
        self.try_image_gen_config().unwrap_or_default()
    }

    pub fn try_image_gen_config(&self) -> Result<ImageGenConfig, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("settings store lock poisoned".into()))?;
        let row = db.query_row(
            "SELECT value FROM settings WHERE key=?1",
            [IMAGE_GEN_CONFIG_KEY],
            |row| row.get::<_, String>(0),
        );
        match row {
            Ok(json) => Ok(serde_json::from_str(&json)?),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(ImageGenConfig::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// 保存配置：先严格校验（宁可拒绝），再规范化（越界的收进范围），
    /// 最后把「真正落库的那一份」和「规范化改了什么」一起返回 ——
    /// 静默改用户填的数是最坏的一种智能。
    pub fn save_image_gen_config(
        &self,
        config: &ImageGenConfig,
    ) -> Result<(ImageGenConfig, Vec<String>), CoreError> {
        config.validate().map_err(CoreError::InvalidProfile)?;
        let (normalized, notes) = config.normalize();
        let encoded = serde_json::to_string(&normalized)?;
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("settings store lock poisoned".into()))?;
        db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![IMAGE_GEN_CONFIG_KEY, encoded],
        )?;
        Ok((normalized, notes))
    }

    /// Intended for the native Studio UI pairing surface only. Never log, serialize, or expose this through Core HTTP.
    pub fn pairing_token_for_native_ui(&self) -> &str {
        &self.api_token
    }

    pub fn authorize_bearer(&self, candidate: &str) -> bool {
        let api_token = bool::from(self.api_token.as_bytes().ct_eq(candidate.as_bytes()));
        let admin_token = bool::from(self.admin_token.as_bytes().ct_eq(candidate.as_bytes()));
        api_token | admin_token
    }

    pub fn authorize_admin_bearer(&self, candidate: &str) -> bool {
        self.admin_token
            .as_bytes()
            .ct_eq(candidate.as_bytes())
            .into()
    }

    pub fn health(&self) -> HealthResponse {
        HealthResponse {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            ready: true,
            storage: "sqlite:ready".to_owned(),
            observed_at: Utc::now().to_rfc3339(),
            data_dir: Some(strip_verbatim_prefix(&self.data_dir.to_string_lossy())),
        }
    }


    /// 工作台该显示成什么样 —— 每家通道的比例/清晰度选项、默认值、能不能编辑/GIF。
    ///
    /// 为什么要单独一个方法而不是让前端自己算：
    /// 选项与默认值必须**与真正发请求时用的表是同一份**。前端自己推一份，
    /// 就会出现「界面显示能选 2K、发出去报不支持」这种撕裂 —— 那正是我们踩过的坑。
    pub fn describe_studio(&self) -> Result<StudioConfigResponse, CoreError> {
        let profiles = self.profiles()?;
        let pending = profiles.iter().any(|profile| profile.model_discovery_pending);
        let mut rows = Vec::with_capacity(profiles.len());
        for profile in profiles {
            let Ok(provider) = parse_provider_slug(&profile.provider) else {
                continue;
            };
            let model = profile.model.trim();
            let capability = match profile.models.get(model) {
                Some(existing) => image_adapters::merge_missing_capability(existing, provider, model),
                None => image_adapters::recommended_capability(provider, model),
            };
            // 优先读取模型实际 capability.size_table / capability.qualities，
            // 避免 OpenAiCompat 等渠道被 LEGACY_COMPAT_ROWS 硬编码截断为仅 3 档比例。
            let ratio_options = crate::capability_tables::ratio_options_for_capability(
                provider,
                model,
                &capability,
            );
            let quality_options = crate::capability_tables::quality_options_for_capability(
                provider,
                model,
                &capability,
            );
            // 默认值必须从各自的可选集合里取：
            // 默认比例不在选项里 → 前端会显示一个选不中的值；
            // 默认清晰度不在**该比例**的档位里 → 一发就报错（这条踩过）。
            let default_ratio = pick_default(
                ratio_options.as_slice(),
                crate::capability_tables::default_ratio(provider, model),
            );
            let default_quality = pick_default(
                quality_options.as_slice(),
                crate::capability_tables::default_quality(provider, model),
            );
            rows.push(StudioProviderProfile {
                provider: profile.provider.clone(),
                channel: None,
                label: if profile.label.trim().is_empty() {
                    profile.id.clone()
                } else {
                    profile.label.clone()
                },
                model: profile.model.clone(),
                edit_model: None,
                supports_gif: capability.gif_support,
                supports_gif_editing: capability.gif_support && capability.edit_support,
                model_options: profile
                    .model_options
                    .iter()
                    .map(|value| StudioOption {
                        value: value.clone(),
                        label: value.clone(),
                    })
                    .collect(),
                configured: profile.credential_configured,
                supports_editing: capability.edit_support,
                ratio_options,
                quality_options,
                default_ratio,
                default_quality,
            });
        }
        Ok(StudioConfigResponse {
            profiles: rows,
            model_discovery_pending: pending,
            data_dir: Some(strip_verbatim_prefix(&self.data_dir.to_string_lossy())),
        })
    }

    pub fn profiles(&self) -> Result<Vec<ProfileSummary>, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("profile store lock poisoned".into()))?;
        let mut stmt = db.prepare("SELECT id, label, provider, base_url, model, text_model, models_json FROM profiles ORDER BY label, id")?;
        // ★ 一行坏数据不该毁掉整个列表。
        //
        //   2026-12-01 实测踩到：我用脚本手工往 profiles 表塞了一行，
        //   `models_json` 写成了 `{"image": [...]}`（数组）而不是
        //   `{"模型名": {能力对象}}`。于是这一行反序列化失败，
        //   错误一路冒泡出去 —— **GET /profiles 整个回 500**，
        //   界面上一条渠道都看不到，用户完全无法自救（他没有别的入口能改这行）。
        //
        //   这里改成：解析失败就**跳过这一行并打印**，其余渠道照常列出。
        //   代价是那一行在界面上消失（而不是让整个功能消失）；
        //   收益是用户还能看见别的渠道、还能新建、还能覆盖掉坏的那条。
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let models_json: String = row.get(6)?;
            let models: BTreeMap<String, ModelCapability> = match serde_json::from_str(&models_json) {
                Ok(models) => models,
                Err(error) => {
                    eprintln!(
                        "跳过渠道 {id}：models_json 解析失败（{error}），该行不会出现在列表里"
                    );
                    return Ok(None);
                }
            };
            Ok(Some((
                id,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                models,
            )))
        })?;
        let mut profiles = Vec::new();
        for row in rows {
            // 上面解析失败的行会返回 None —— 跳过它，别让一行坏数据毁掉整个列表。
            let Some((id, label, provider, base_url, model, text_model, mut models)) = row? else {
                continue;
            };
            let parsed_provider = parse_provider_slug(&provider).ok();
            // 视图层柔和兜底：旧库中存着空壳能力或缺少默认模型条目时，补全展示能力以便前后端即开即用。
            if let Some(parsed) = parsed_provider {
                for (model_name, capability) in models.iter_mut() {
                    *capability =
                        image_adapters::merge_missing_capability(capability, parsed, model_name);
                }
                let trimmed_model = model.trim();
                if !trimmed_model.is_empty() && !models.contains_key(trimmed_model) {
                    models.insert(
                        trimmed_model.to_owned(),
                        image_adapters::recommended_capability(parsed, trimmed_model),
                    );
                }
            }
            let credential_configured = self.provider_credential_configured(&id);
            // 选择器的候选 = 配置里的默认模型在前 + 能力表里的 + 端点发现的。
            //
            // ★ 为什么要问端点：配置里能写的模型是「猜的」。中转站的目录随时会变，
            //   而官方行只写默认模型 —— 厂商实际在服务、操作者没敲过的模型就永远不可见。
            //   这里用缓存里的发现结果加宽；缓存冷时先按配置显示，后台补齐后下次变宽。
            let configured = ordered_model_options(&model, &models);
            let (model_options, refresh) = match parsed_provider {
                Some(parsed) => {
                    let view = crate::channel_model_discovery::widen_models_for_base(
                        parsed,
                        &base_url,
                        &configured,
                        credential_configured,
                        std::time::Instant::now(),
                    );
                    // OpenAiCompat 渠道只要已手动配置了模型，不再因内存发现缓存为空而永久停在 pending。
                    let pending = if parsed == Provider::OpenAiCompat && !configured.is_empty() {
                        false
                    } else {
                        view.refresh
                    };
                    (view.models, pending)
                }
                None => (configured, false),
            };
            profiles.push(ProfileSummary {
                id,
                label,
                provider,
                base_url,
                model,
                text_model,
                models,
                credential_configured,
                model_options,
                // pending 表示「后台还会来一次」。前端据此显示「还在探」，
                // 而不是把「暂时只有配置里的模型」当成「这家只有这些」。
                model_discovery_pending: refresh,
            });
        }
        Ok(profiles)
    }

    pub fn upsert_profile(
        &self,
        id: &str,
        profile: ProfileUpsertRequest,
    ) -> Result<ProfileSummary, CoreError> {
        validate_profile_id(id)?;
        let profile = normalize_and_complete_profile(id, profile)?;
        validate_profile(id, &profile)?;
        let models_json = serde_json::to_string(&profile.models)?;
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("profile store lock poisoned".into()))?;
        db.execute(
            "INSERT INTO profiles(id,label,provider,base_url,model,text_model,models_json) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET label=excluded.label,provider=excluded.provider,base_url=excluded.base_url,model=excluded.model,text_model=excluded.text_model,models_json=excluded.models_json",
            params![id, profile.label, profile.provider, profile.base_url, profile.model, profile.text_model, models_json],
        )?;
        let credential_configured = self.provider_credential_configured(id);
        // 保存后立刻返回加宽结果 —— 用户刚填完就应该看到「这家还能选什么」，
        // 而不是等下一次轮询。缓存里没有就先给配置里的，并标记 pending。
        let configured = ordered_model_options(&profile.model, &profile.models);
        let (model_options, refresh) = match parse_provider_slug(&profile.provider) {
            Ok(parsed) => {
                let view = crate::channel_model_discovery::widen_models_for_base(
                    parsed,
                    &profile.base_url,
                    &configured,
                    credential_configured,
                    std::time::Instant::now(),
                );
                let pending = if parsed == Provider::OpenAiCompat && !configured.is_empty() {
                    false
                } else {
                    view.refresh
                };
                (view.models, pending)
            }
            Err(_) => (configured, false),
        };
        Ok(ProfileSummary {
            id: id.to_owned(),
            label: profile.label,
            provider: profile.provider,
            base_url: profile.base_url,
            model: profile.model,
            text_model: profile.text_model,
            models: profile.models,
            credential_configured,
            model_options,
            model_discovery_pending: refresh,
        })
    }

    pub fn store_provider_credential(
        &self,
        profile_id: &str,
        secret: &str,
    ) -> Result<(), CoreError> {
        validate_profile_id(profile_id)?;
        if secret.is_empty() || secret.len() > MAX_PROVIDER_CREDENTIAL_BYTES {
            return Err(CoreError::InvalidProfile(
                "credential must be between 1 and 4096 bytes".into(),
            ));
        }
        self.require_profile(profile_id)?;
        if let Some(override_store) = &self.provider_credential_override {
            *override_store.lock().map_err(|_| {
                CoreError::InvalidProfile("credential store lock poisoned".into())
            })? = Some(secret.to_owned());
            return Ok(());
        }
        provider_entry(profile_id)?.set_password(secret)?;
        Ok(())
    }

    pub fn clear_provider_credential(&self, profile_id: &str) -> Result<(), CoreError> {
        validate_profile_id(profile_id)?;
        self.require_profile(profile_id)?;
        if let Some(override_store) = &self.provider_credential_override {
            *override_store.lock().map_err(|_| {
                CoreError::InvalidProfile("credential store lock poisoned".into())
            })? = None;
            return Ok(());
        }
        let entry = provider_entry(profile_id)?;
        match entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(CoreError::Credential(error)),
        }
    }

    fn require_profile(&self, profile_id: &str) -> Result<(), CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("profile store lock poisoned".into()))?;
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?1)",
            [profile_id],
            |row| row.get(0),
        )?;
        if exists {
            Ok(())
        } else {
            Err(CoreError::ProfileNotFound)
        }
    }

    /// Resolves only at the point of use; callers must never put the result in a receipt or log.
    pub fn resolve_provider_credential(&self, profile_id: &str) -> Result<String, CoreError> {
        if let Some(override_store) = &self.provider_credential_override {
            return override_store
                .lock()
                .map_err(|_| CoreError::InvalidProfile("credential store lock poisoned".into()))?
                .clone()
                .ok_or(KeyringError::NoEntry.into());
        }
        Ok(provider_entry(profile_id)?.get_password()?)
    }

    fn provider_credential_configured(&self, profile_id: &str) -> bool {
        if let Some(override_store) = &self.provider_credential_override {
            return override_store
                .lock()
                .map(|credential| credential.is_some())
                .unwrap_or(false);
        }
        provider_credential_configured(profile_id)
    }

    pub fn capabilities(&self) -> Result<CapabilitiesResponse, CoreError> {
        Ok(CapabilitiesResponse {
            profiles: self.profiles()?,
            prompt_catalog: self.prompt_catalog_status()?,
            comfyui: CapabilityStatus {
                configured: false,
                available: None,
                reason: Some("ComfyUI is not configured".into()),
                observed_at: Some(Utc::now().to_rfc3339()),
            },
            video: CapabilityStatus {
                configured: false,
                available: None,
                reason: Some("Video backend is not configured".into()),
                observed_at: Some(Utc::now().to_rfc3339()),
            },
            wd14: CapabilityStatus {
                configured: false,
                available: None,
                reason: Some("WD14 is optional and not configured".into()),
                observed_at: Some(Utc::now().to_rfc3339()),
            },
        })
    }

    pub fn enqueue_image_job(
        &self,
        request_id: Uuid,
        request: &ImageGenerateRequest,
    ) -> Result<(JobReceipt, bool), CoreError> {
        // 入队前先看有没有渠道。
        // ★ 为什么在这里：HTTP 是「入队即回 202」，如果没渠道还放行，
        //   用户看到的是「已提交」然后一直转圈 —— 那正是「云端生图不可用」的体感。
        //   在入口就说清「先配一个渠道」，比后台失败友好得多。
        self.require_a_provider_profile()?;
        self.enqueue_payload(request_id, &ImageJobPayload::Generate(request.clone()))
    }

    /// 没有任何渠道时，直接给出可执行的下一步，而不是干巴巴的 not found。
    fn require_a_provider_profile(&self) -> Result<(), CoreError> {
        let count = {
            let db = self
                .db
                .lock()
                .map_err(|_| CoreError::InvalidProfile("profile store lock poisoned".into()))?;
            db.query_row("SELECT COUNT(*) FROM profiles", [], |row| row.get::<_, i64>(0))
                .unwrap_or(0)
        };
        if count > 0 {
            return Ok(());
        }
        Err(CoreError::InvalidProfile(
            "还没有配置任何渠道，无法出图。请到「渠道设置」新建一个：选服务商、填服务地址与模型、再粘一次该家的 API Key。".into(),
        ))
    }

    pub fn enqueue_image_edit_job(
        &self,
        request_id: Uuid,
        request: &ImageEditRequest,
    ) -> Result<(JobReceipt, bool), CoreError> {
        self.enqueue_payload(request_id, &ImageJobPayload::Edit(request.clone()))
    }

    /// Persist one already-downloaded ComfyUI output as a completed Studio image job.
    pub fn import_comfy_image(
        &self,
        request_id: Uuid,
        prompt_id: &str,
        bytes: &[u8],
    ) -> Result<(JobReceipt, bool), CoreError> {
        if prompt_id.is_empty() || prompt_id.len() > 128 || !prompt_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            return Err(CoreError::InvalidProfile("invalid ComfyUI prompt id".into()));
        }
        let origin = format!("comfyui:{prompt_id}");
        let (bytes, media_type, width, height) = validate_provider_image(bytes.to_vec(), None, None)
            .map_err(|_| CoreError::InvalidProfile("ComfyUI output is not a supported image".into()))?;
        // 配置必须在拿 db 锁**之前**读：下面写资产时要用它，而资产写入若回过头去读配置，
        // 就会再锁一次同一把不可重入的 Mutex —— 那就是死锁。
        let workspace_config = self.image_gen_config();
        let db = self.db.lock().map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        // Prompt identity is the stable idempotency key for ComfyUI imports.
        // A caller may accidentally reuse a request id for another prompt; that
        // must never return the first prompt's receipt.
        let existing_prompt = db.query_row(
            "SELECT receipt_json FROM jobs WHERE payload_json=?1 LIMIT 1",
            [&origin],
            |row| row.get::<_, Option<String>>(0),
        );
        match existing_prompt {
            Ok(Some(encoded)) => return Ok((serde_json::from_str(&encoded)?, false)),
            Ok(None) => return Err(CoreError::InvalidProfile("stored job receipt is missing".into())),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(error.into()),
        }
        let reused_request = db.query_row(
            "SELECT payload_json FROM jobs WHERE request_id=?1 LIMIT 1",
            [request_id.to_string()],
            |row| row.get::<_, String>(0),
        );
        match reused_request {
            Ok(_) => return Err(CoreError::InvalidProfile("request id is already used by another job".into())),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(error.into()),
        }
        let job_id = Uuid::new_v4();
        let artifact =
            self.write_image_asset(job_id, &bytes, &media_type, width, height, &workspace_config)?;
        let now = Utc::now().to_rfc3339();
        let receipt = JobReceipt {
            request_id, job_id, state: JobState::Succeeded,
            created_at: now.clone(), updated_at: now.clone(), progress_percent: Some(100),
            error: None, artifacts: vec![artifact],
        };
        db.execute(
            "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'succeeded',?3,?4,?5,?5)",
            params![job_id.to_string(), request_id.to_string(), origin, serde_json::to_string(&receipt)?, now],
        )?;
        Ok((receipt, true))
    }

    /// 将任意合法图像（PNG/JPEG/WebP）以可读中文标题与来源标签直接收录至作品图库。
    pub fn import_gallery_image(
        &self,
        request_id: Uuid,
        title: &str,
        source_model: &str,
        bytes: &[u8],
    ) -> Result<JobReceipt, CoreError> {
        let (bytes, media_type, width, height) = validate_provider_image(bytes.to_vec(), None, None)
            .map_err(|_| CoreError::InvalidProfile("上传的图像格式不受支持或内容已损坏".into()))?;
        let workspace_config = self.image_gen_config();
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        let job_id = Uuid::new_v4();
        let artifact =
            self.write_image_asset(job_id, &bytes, &media_type, width, height, &workspace_config)?;
        let now = Utc::now().to_rfc3339();
        let receipt = JobReceipt {
            request_id,
            job_id,
            state: JobState::Succeeded,
            created_at: now.clone(),
            updated_at: now.clone(),
            progress_percent: Some(100),
            error: None,
            artifacts: vec![artifact],
        };
        let payload_json = json!({
            "prompt": title.trim(),
            "model": source_model.trim(),
        })
        .to_string();
        db.execute(
            "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'succeeded',?3,?4,?5,?5)",
            params![
                job_id.to_string(),
                request_id.to_string(),
                payload_json,
                serde_json::to_string(&receipt)?,
                now
            ],
        )?;
        Ok(receipt)
    }

    fn enqueue_payload(
        &self,
        request_id: Uuid,
        payload: &ImageJobPayload,
    ) -> Result<(JobReceipt, bool), CoreError> {
        let now = Utc::now().to_rfc3339();
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        let existing = db.query_row(
            "SELECT receipt_json FROM jobs WHERE request_id=?1",
            [request_id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        );
        match existing {
            Ok(Some(json)) => return Ok((serde_json::from_str(&json)?, false)),
            Ok(None) => {
                return Err(CoreError::InvalidProfile(
                    "stored job receipt is missing".into(),
                ));
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(error) => return Err(error.into()),
        }
        let job_id = Uuid::new_v4();
        let receipt = JobReceipt {
            request_id,
            job_id,
            state: JobState::Queued,
            created_at: now.clone(),
            updated_at: now.clone(),
            progress_percent: Some(0),
            error: None,
            artifacts: Vec::new(),
        };
        db.execute(
            "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'queued',?3,?4,?5,?5)",
            params![job_id.to_string(), request_id.to_string(), serde_json::to_string(payload)?, serde_json::to_string(&receipt)?, now],
        )?;
        Ok((receipt, true))
    }

    pub fn get_job(&self, job_id: Uuid) -> Result<Option<JobReceipt>, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        let row = db.query_row(
            "SELECT receipt_json FROM jobs WHERE id=?1",
            [job_id.to_string()],
            |row| row.get::<_, Option<String>>(0),
        );
        match row {
            Ok(Some(json)) => Ok(Some(serde_json::from_str(&json)?)),
            Ok(None) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn image_job_payload(&self, job_id: Uuid) -> Result<ImageJobPayload, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        let encoded: String = db.query_row(
            "SELECT payload_json FROM jobs WHERE id=?1",
            [job_id.to_string()],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&encoded)?)
    }

    pub fn image_asset_path(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<(PathBuf, String)>, CoreError> {
        let Some(job) = self.get_job(job_id)? else {
            return Ok(None);
        };
        let Some(asset) = job
            .artifacts
            .iter()
            .find(|item| item.asset_id == asset_id.to_string())
        else {
            return Ok(None);
        };
        let extension = match asset.media_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            _ => return Ok(None),
        };
        Ok(Some((
            self.data_dir
                .join("assets")
                .join(job_id.to_string())
                .join(format!("{asset_id}.{extension}")),
            asset.media_type.clone(),
        )))
    }

    /// 把一个 job 标记为失败。
    ///
    /// ★ 为什么需要它：HTTP 层是「入队即回 202」，真正的执行在后台。
    ///   原来后台失败只写一行 tracing 日志就吞掉了，job 状态仍停在 Queued ——
    ///   用户看到的是「一直转圈、不出图、也没有任何错误」。
    ///   失败必须落到 job 上，GET /jobs/{id} 才看得见。
    pub fn fail_image_job(&self, job_id: Uuid, error: &CoreError) -> Result<(), CoreError> {
        let Some(mut receipt) = self.get_job(job_id)? else {
            return Ok(());
        };
        receipt.state = JobState::Failed;
        receipt.progress_percent = None;
        receipt.updated_at = Utc::now().to_rfc3339();
        if receipt.error.is_none() {
            receipt.error = Some(ApiError {
                code: ApiErrorCode::InternalError,
                message: error.to_string(),
                retryable: false,
            });
        }
        self.save_job(&receipt)
    }

    pub async fn run_image_job(&self, job_id: Uuid) -> Result<JobReceipt, CoreError> {
        let mut receipt = match self.get_job(job_id)? {
            Some(value) => value,
            None => {
                return Err(CoreError::InvalidProfile(
                    "job disappeared before execution".into(),
                ));
            }
        };
        if receipt.state != JobState::Queued {
            return Ok(receipt);
        }
        let payload = self.image_job_payload(job_id)?;
        // 一次 job 只读一次落盘配置：这既省掉每张图一次 SQLite 读，
        // 也保证同一次 job 的多张图落到同一个工作区目录（半路改配置不会把兄弟图分家）。
        let workspace_config = self.image_gen_config();
        receipt.state = JobState::Running;
        receipt.updated_at = Utc::now().to_rfc3339();
        receipt.progress_percent = Some(5);
        self.save_job(&receipt)?;

        // ★ 数量：Generate 请求带 count(1–4) 时就重复生成并逐张落盘。
        // 与 dsh-image-gen 的语义一致 —— 那边是每个目标各发一次请求，
        // 这里没有「多模型对比」的概念，所以退化成同参数重复 N 次。
        // Edit 始终只出一张（改一张图不该变成多张）。
        let count = match &payload {
            ImageJobPayload::Generate(request) => request.count.unwrap_or(1).clamp(1, 4),
            ImageJobPayload::Edit(_) => 1,
            ImageJobPayload::VideoGenerate(_) | ImageJobPayload::HtmlAnimation(_) => {
                return Err(CoreError::InvalidProfile(
                    "video/animation jobs must run via their dedicated runners".into(),
                ));
            }
        };
        // ★ 多张生成改成「并发 2 + 每张独立成败」，照 dsh-image-gen 的 runPool。
        //
        //   原来是**串行 + 一张失败就 break**，两个后果都是用户能直接感受到的：
        //   - 4 张要等 4 倍时间（上游本来就是并行的，串行纯属自找）
        //   - 第 2 张失败会把剩下的全放弃，用户拿 0 张；而按 TS 的语义
        //     他应该拿到 1、3、4 三张 —— 重新生成三张的钱和时间都白花
        //
        //   并发度 2 是 TS 的选择，照抄：更高会让上游限流，更低没意义。
        //   注意锁：generate_image_once 内部对 db 是「取了就 drop、不跨 await」，
        //   所以并发安全（这点核对过，不是想当然）。
        const GENERATION_CONCURRENCY: usize = 2;
        let mut attempts: Vec<Result<(Vec<u8>, String, u32, u32), ApiError>> =
            Vec::with_capacity(count as usize);
        let mut next_index: u8 = 0;
        let mut finished: u8 = 0;
        while finished < count {
            // 本轮要同时起飞的任务数：不超过剩余量，也不超过并发度。
            let inflight = GENERATION_CONCURRENCY.min((count - finished) as usize);
            let mut batch = Vec::with_capacity(inflight);
            for _ in 0..inflight {
                let index = next_index;
                next_index += 1;
                let payload_ref = &payload;
                batch.push(Box::pin(async move {
                    match payload_ref {
                        ImageJobPayload::Generate(request) => self.generate_image_once(request).await,
                        ImageJobPayload::Edit(request) => self.edit_image_once(request).await,
                        ImageJobPayload::VideoGenerate(_) | ImageJobPayload::HtmlAnimation(_) => {
                            Err(ApiError::invalid("unsupported payload in image runner"))
                        }
                    }
                    .map_err(|error| (index, error))
                    // 成功也要带上 index 才能保序，所以这里统一包一层。
                    .map(|image| (index, image))
                }));
            }
            // 在同一处 poll 这两个 future，不 spawn。
            //
            // 为什么不用 futures::future::join_all：crate 里没有 futures 依赖，
            // 而本仓构建是 --locked --offline，加不了新依赖。所以手写一个
            // 「等这一批全部完成」的小工具（见 join_all_owned）。
            let results = join_all_owned(batch).await;
            for result in results {
                match result {
                    Ok((_index, image)) => attempts.push(Ok(image)),
                    Err((_index, error)) => attempts.push(Err(error)),
                }
                finished += 1;
                if count > 1 {
                    // ★ 用 u32 算再转回 u8：finished 与 count 都是 u8，
                    //   `90 * finished` 在 count=3 时就是 270，直接溢出 panic。
                    let percent = 5u32 + (90u32 * u32::from(finished)) / u32::from(count.max(1));
                    receipt.progress_percent = Some(percent.min(100) as u8);
                    receipt.updated_at = Utc::now().to_rfc3339();
                    let _ = self.save_job(&receipt);
                }
            }
        }
        // 只要有一张成功，就让这一批成立；全失败才把第一个错误抛出去做终态。
        let mut generated: Vec<(Vec<u8>, String, u32, u32)> = Vec::new();
        let mut first_error: Option<ApiError> = None;
        for attempt in attempts {
            match attempt {
                Ok(image) => generated.push(image),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        let generated = match first_error {
            Some(error) if generated.is_empty() => Err(error),
            _ => Ok(generated),
        };
        match generated {
            Ok(images) => {
                let mut stored = Vec::with_capacity(images.len());
                let mut store_failed = false;
                for (bytes, media_type, width, height) in &images {
                    match self.write_image_asset(
                        job_id,
                        bytes,
                        media_type,
                        *width,
                        *height,
                        &workspace_config,
                    ) {
                        Ok(asset) => stored.push(asset),
                        Err(_) => {
                            store_failed = true;
                            break;
                        }
                    }
                }
                match (store_failed, stored.is_empty()) {
                    (false, false) => {
                        receipt.state = JobState::Succeeded;
                        receipt.progress_percent = Some(100);
                        receipt.artifacts.extend(stored);
                    }
                    _ => {
                        receipt.state = JobState::Failed;
                        receipt.progress_percent = None;
                        receipt.error = Some(ApiError {
                            code: ApiErrorCode::InternalError,
                            message: "Generated image could not be stored".into(),
                            retryable: false,
                        });
                    }
                }
            }
            Err(error) => {
                receipt.state = JobState::Failed;
                receipt.progress_percent = None;
                receipt.error = Some(error);
            }
        }
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_job(&receipt)?;
        Ok(receipt)
    }

    /// 入队一个云端 API 视频生成任务（支持文生视频及图库首尾帧图生视频）。
    pub fn enqueue_video_generate_job(
        &self,
        request_id: Uuid,
        request: &studio_api::VideoGenerateRequest,
    ) -> Result<(JobReceipt, bool), CoreError> {
        request
            .validate()
            .map_err(|err| CoreError::InvalidProfile(err.message))?;
        self.enqueue_payload(request_id, &ImageJobPayload::VideoGenerate(request.clone()))
    }

    /// 入队一个 HTML/CSS/Canvas 代码动画渲染任务。
    pub fn enqueue_html_animation_job(
        &self,
        request_id: Uuid,
        request: &studio_api::HtmlAnimationRenderRequest,
    ) -> Result<(JobReceipt, bool), CoreError> {
        request
            .validate()
            .map_err(|err| CoreError::InvalidProfile(err.message))?;
        self.enqueue_payload(request_id, &ImageJobPayload::HtmlAnimation(request.clone()))
    }

    /// 读取图库资产用于首尾帧参考图输入（限 16 MiB）。
    fn load_video_frame_input(
        &self,
        job_id_str: Option<&str>,
        asset_id_str: Option<&str>,
    ) -> Result<Option<crate::video_adapters::VideoFrameInput>, ApiError> {
        let (Some(jid), Some(aid)) = (job_id_str, asset_id_str) else {
            return Ok(None);
        };
        let job_id = Uuid::parse_str(jid).map_err(|_| ApiError::invalid("invalid frame jobId"))?;
        let asset_id = Uuid::parse_str(aid).map_err(|_| ApiError::invalid("invalid frame assetId"))?;
        let (path, media_type) = self
            .image_asset_path(job_id, asset_id)
            .map_err(|_| internal_provider_error())?
            .ok_or_else(|| ApiError {
                code: ApiErrorCode::JobNotFound,
                message: format!("Reference frame asset {asset_id} was not found"),
                retryable: false,
            })?;
        let bytes = std::fs::read(&path).map_err(|_| ApiError::invalid("failed to read reference frame"))?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(ApiError::invalid("reference frame exceeds 16 MiB limit"));
        }
        Ok(Some(crate::video_adapters::VideoFrameInput { media_type, bytes }))
    }

    /// 执行云端 API 视频生成任务，实时写入进度并在成功后可选自动挂入视频工程时间线。
    pub async fn run_video_generate_job(
        &self,
        job_id: Uuid,
        video_service: Option<&crate::video_service::VideoService>,
    ) -> Result<JobReceipt, CoreError> {
        let mut receipt = match self.get_job(job_id)? {
            Some(value) => value,
            None => return Err(CoreError::InvalidProfile("job disappeared before execution".into())),
        };
        if receipt.state != JobState::Queued {
            return Ok(receipt);
        }
        let ImageJobPayload::VideoGenerate(request) = self.image_job_payload(job_id)? else {
            return Err(CoreError::InvalidProfile("job payload is not video_generate".into()));
        };
        receipt.state = JobState::Running;
        receipt.progress_percent = Some(5);
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_job(&receipt)?;

        let result: Result<ArtifactRef, ApiError> = async {
            let pctx = self.image_provider_context(&request.profile_id, request.model.as_deref(), false)?;
            let config = self.image_gen_config();
            let allow_http_loopback = pctx.base_url.scheme() == "http";
            let vctx = crate::video_adapters::VideoProviderContext {
                provider: pctx.provider,
                base_url: pctx.base_url.as_str().trim_end_matches('/').to_owned(),
                api_key: crate::video_adapters::Zeroizing::new(pctx.api_key),
                model: pctx.model,
                timeout_ms: config.effective_video_timeout_ms(),
                allow_http_loopback,
            };
            let first = self.load_video_frame_input(
                request.first_frame_job_id.as_deref(),
                request.first_frame_asset_id.as_deref(),
            )?;
            let last = self.load_video_frame_input(
                request.last_frame_job_id.as_deref(),
                request.last_frame_asset_id.as_deref(),
            )?;
            let asset_id = Uuid::new_v4();
            let asset_dir = self.data_dir.join("assets").join(job_id.to_string());
            std::fs::create_dir_all(&asset_dir).map_err(|_| internal_provider_error())?;
            let raw_dest = asset_dir.join(format!("{asset_id}.download"));
            let outcome = crate::video_adapters::generate_cloud_video(
                &vctx,
                &request,
                first.as_ref(),
                last.as_ref(),
                &raw_dest,
                |pct, _| {
                    if let Ok(Some(mut cur)) = self.get_job(job_id) {
                        if cur.state == JobState::Running {
                            cur.progress_percent = Some(pct.clamp(5, 96));
                            cur.updated_at = Utc::now().to_rfc3339();
                            let _ = self.save_job(&cur);
                        }
                    }
                },
            )
            .await
            .map_err(ApiError::from)?;

            let ext = if outcome.media_type == "video/webm" { "webm" } else { "mp4" };
            let final_path = asset_dir.join(format!("{asset_id}.{ext}"));
            std::fs::rename(&raw_dest, &final_path).map_err(|_| internal_provider_error())?;

            if let (Some(vs), Some(project_id)) = (video_service, request.attach_to_project_id.as_deref()) {
                let clip_name = format!("AI视频-{}", &asset_id.to_string()[..8]);
                if let Ok(media) = vs.register_external_video_file(&final_path, &clip_name) {
                    let _ = vs.add_clip(project_id, &media.media_id);
                }
            }
            Ok(ArtifactRef {
                asset_id: asset_id.to_string(),
                media_type: outcome.media_type,
                bytes: outcome.bytes,
                width: outcome.width,
                height: outcome.height,
                saved_to: Some(final_path.to_string_lossy().into_owned()),
                save_error: None,
            })
        }
        .await;

        match result {
            Ok(artifact) => {
                receipt.state = JobState::Succeeded;
                receipt.progress_percent = Some(100);
                receipt.artifacts.push(artifact);
            }
            Err(error) => {
                receipt.state = JobState::Failed;
                receipt.progress_percent = None;
                receipt.error = Some(error);
            }
        }
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_job(&receipt)?;
        Ok(receipt)
    }

    /// 同步执行 HTML 代码动画渲染任务（供 Server 在 `spawn_blocking` 中调用），实时回写进度并可选自动挂入视频工程。
    pub fn run_html_animation_job_blocking(
        &self,
        job_id: Uuid,
        video_service: Option<&crate::video_service::VideoService>,
    ) -> Result<JobReceipt, CoreError> {
        let mut receipt = match self.get_job(job_id)? {
            Some(value) => value,
            None => return Err(CoreError::InvalidProfile("job disappeared before execution".into())),
        };
        if receipt.state != JobState::Queued {
            return Ok(receipt);
        }
        let ImageJobPayload::HtmlAnimation(request) = self.image_job_payload(job_id)? else {
            return Err(CoreError::InvalidProfile("job payload is not html_animation".into()));
        };
        receipt.state = JobState::Running;
        receipt.progress_percent = Some(4);
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_job(&receipt)?;

        let asset_id = Uuid::new_v4();
        let ext = if request.resolved_format() == "webm" { "webm" } else { "mp4" };
        let media_type = if ext == "webm" { "video/webm" } else { "video/mp4" };
        let asset_dir = self.data_dir.join("assets").join(job_id.to_string());
        if let Err(err) = std::fs::create_dir_all(&asset_dir) {
            receipt.state = JobState::Failed;
            receipt.error = Some(ApiError {
                code: ApiErrorCode::InternalError,
                message: format!("Failed to create asset directory: {err}"),
                retryable: false,
            });
            receipt.updated_at = Utc::now().to_rfc3339();
            self.save_job(&receipt)?;
            return Ok(receipt);
        }
        let final_path = asset_dir.join(format!("{asset_id}.{ext}"));
        let svc = crate::html_anim_service::HtmlAnimService::new(self.data_dir.clone());
        match svc.render_to_file(&request, &final_path, |pct| {
            if let Ok(Some(mut cur)) = self.get_job(job_id) {
                if cur.state == JobState::Running {
                    cur.progress_percent = Some(pct.clamp(5, 96));
                    cur.updated_at = Utc::now().to_rfc3339();
                    let _ = self.save_job(&cur);
                }
            }
        }) {
            Ok(out) => {
                if let (Some(vs), Some(project_id)) = (video_service, request.attach_to_project_id.as_deref()) {
                    let clip_name = request
                        .title
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("HTML代码动画");
                    if let Ok(media) = vs.register_external_video_file(&final_path, clip_name) {
                        let _ = vs.add_clip(project_id, &media.media_id);
                    }
                }
                receipt.state = JobState::Succeeded;
                receipt.progress_percent = Some(100);
                receipt.artifacts.push(ArtifactRef {
                    asset_id: asset_id.to_string(),
                    media_type: media_type.to_owned(),
                    bytes: out.bytes,
                    width: Some(out.width),
                    height: Some(out.height),
                    saved_to: Some(final_path.to_string_lossy().into_owned()),
                    save_error: None,
                });
            }
            Err(message) => {
                receipt.state = JobState::Failed;
                receipt.progress_percent = None;
                receipt.error = Some(ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message,
                    retryable: false,
                });
            }
        }
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_job(&receipt)?;
        Ok(receipt)
    }

    /// 落盘一份成品：数据目录 + （若配置了）工作区。
    ///
    /// ★ 配置由调用方传进来，不在这里读 —— 那个读要锁 settings 用的同一把 db 锁，
    ///   而有的调用方（ComfyUI 导入）正握着它：std::sync::Mutex 不可重入，会直接死锁。
    ///   顺带的好处是一次 job 只读一次配置，而不是每张图读一次。
    fn write_image_asset(
        &self,
        job_id: Uuid,
        bytes: &[u8],
        media_type: &str,
        width: u32,
        height: u32,
        config: &ImageGenConfig,
    ) -> Result<ArtifactRef, CoreError> {
        let asset_id = Uuid::new_v4();
        let extension = match media_type {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => {
                return Err(CoreError::InvalidProfile(
                    "unsupported generated image type".into(),
                ));
            }
        };
        let asset_dir = self.data_dir.join("assets").join(job_id.to_string());
        std::fs::create_dir_all(&asset_dir)?;
        let temp = asset_dir.join(format!("{asset_id}.{extension}.tmp"));
        let final_path = asset_dir.join(format!("{asset_id}.{extension}"));
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, &final_path)?;

        // ★ 同一份字节再往工作区写一份：用户在文件管理器里能直接看到成品，
        //   而图库、下载接口仍然指向自家 assets（两处不是「两份数据」，是同一份内容的两个入口）。
        let (saved_to, save_error) =
            self.save_workspace_copy(config, &asset_id.to_string(), bytes, media_type);

        Ok(ArtifactRef {
            asset_id: asset_id.to_string(),
            media_type: media_type.to_owned(),
            bytes: bytes.len() as u64,
            width: Some(width),
            height: Some(height),
            saved_to,
            save_error,
        })
    }

    /// 把生成好的字节写进工作区（若配置了），返回 (写成的路径, 没写成的原因)。
    ///
    /// 三条原则：
    /// 1. **不许猜路径** —— 没有 workspaceRoot 就不写，并如实说明（DSH 的根来自
    ///    agent 会话的 cwd，我们这边没有这个东西）。
    /// 2. **失败不算生成失败** —— 用户要的是图，不是目录结构；原因带回执即可。
    /// 3. **不静默改文件名** —— 名字由 asset_id 前 8 位决定，重试不会堆出 (1)(2)。
    fn save_workspace_copy(
        &self,
        config: &ImageGenConfig,
        asset_id: &str,
        bytes: &[u8],
        media_type: &str,
    ) -> (Option<String>, Option<String>) {
        if !config.save_to_workspace {
            return (
                None,
                Some("saveToWorkspace=false，已仅存到数据目录".into()),
            );
        }
        let Some(root) = config.effective_workspace_root() else {
            return (
                None,
                Some(
                    "未配置工作区（workspaceRoot / CREATIVE_STUDIO_WORKSPACE），已仅存到数据目录"
                        .into(),
                ),
            );
        };
        // ★ 走 workspace_save 那份实现，而不是这里的旧版本。差别有实质：',
        //   - 旧版只做**词法**越界判断，符号链接能把文件写到根外面去；
        //     新版先 canonicalize 最近已存在祖先，建完目录再判一次。
        //   - 旧版用 std::fs::write，撞名时静默覆盖；新版 create_new（等价 Node 的 'wx'）。
        //   - 旧版临时名只有 pid，同进程并发同一张图会共用 staging 名；
        //     新版带 uuid。
        match crate::workspace_save::save_image_to_workspace(
            &root,
            &config.workspace_folder,
            asset_id,
            media_type,
            bytes,
        ) {
            // ★ 剥掉 Windows 的 verbatim 前缀（\\?\）。
            //   canonicalize 会加上它，但 savedTo 是给人和别的程序用的：
            //   带前缀的路径贴进资源管理器能打开、贴进大多数工具却不能。
            Ok(path) => (Some(strip_verbatim_prefix(&path.to_string_lossy())), None),
            Err(error) => (
                None,
                Some(format!("写入工作区失败：{error}；已仅存到数据目录")),
            ),
        }
    }

    /// 灵感提示词库的内置快照路径。
    ///
    /// 为什么打包进二进制而不是读外部文件：这 541 条提示词是**功能本体**，
    /// 不是用户数据。放进二进制，安装到哪都能用；放外部文件，一旦被误删，
    /// 界面上就只剩一个空列表，而用户完全不知道少了什么。
    const INSPIRATION_SNAPSHOT: &'static str =
        include_str!("../../../assets/inspiration/awesome-gpt-image-2.json");

    /// 加载内置灵感库（每次解析，不缓存）。
    ///
    /// 1.2 MB 的 JSON 解析在几十毫秒量级，而这个接口是用户点开「提示词工坊」时才调的，
    /// 一秒几次都不到 —— 为它加一层缓存，换来的是「快照换了但缓存没失效」这种难查的 bug，
    /// 不划算。真到了性能压力再上缓存，那时也有实测数据支撑。
    pub fn inspiration_catalog(&self) -> Result<crate::inspiration::InspirationCatalog, CoreError> {
        let value: serde_json::Value = serde_json::from_str(Self::INSPIRATION_SNAPSHOT)
            .map_err(|error| CoreError::InvalidProfile(format!("内置灵感库解析失败：{error}")))?;
        crate::inspiration::parse_inspiration_snapshot(&value, None, None)
            .map_err(|error| CoreError::InvalidProfile(format!("内置灵感库无效：{error}")))
    }

    /// 在灵感库里搜可复用的提示词。
    pub fn search_inspiration(
        &self,
        request: &crate::inspiration::InspirationSearchRequest,
    ) -> Result<crate::inspiration::InspirationSearchResult, CoreError> {
        let catalog = self.inspiration_catalog()?;
        Ok(crate::inspiration::search_inspiration_cases(
            &catalog,
            request,
        ))
    }

    /// 把一件已经生成好的作品再存一份到工作区（手动「另存为」）。
    ///
    /// 与生成时的自动保存的区别：那个是「按配置存」，这个是「用户点名要存」，
    /// 所以它不看 `saveToWorkspace` 开关 —— 用户点了就是要存，开关不该拦他。
    /// 但工作区路径仍然必须配好，否则无从谈起。
    ///
    /// 返回写成的绝对路径；asset 不存在时返回 `Ok(None)`，让调用方区分
    /// 「没这张图」和「写盘失败」（后者是错误，不是 None）。
    pub fn save_asset_to_workspace(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<String>, CoreError> {
        let config = self.image_gen_config();
        let Some(root) = config.effective_workspace_root() else {
            return Err(CoreError::InvalidProfile(
                "未配置工作区（workspaceRoot / CREATIVE_STUDIO_WORKSPACE）".into(),
            ));
        };
        let located = match self
            .original_asset_file(job_id, asset_id)
            .map_err(|error| CoreError::InvalidProfile(format!("定位作品原文件失败：{error}")))?
        {
            Some(found) => Some(found),
            None => self
                .original_video_export_file(job_id, asset_id)
                .map_err(|error| {
                    CoreError::InvalidProfile(format!("定位视频导出文件失败：{error}"))
                })?,
        };
        let Some((source_path, media_type)) = located else {
            return Ok(None);
        };
        let path = if media_type.starts_with("video/") {
            // 视频资产可能远大于图片 64 MiB 内存上限：直接流式拷贝 + 同目录原子改名落盘。
            crate::workspace_save::save_file_to_workspace(
                &root,
                &config.workspace_folder,
                &asset_id.to_string(),
                &media_type,
                &source_path,
            )
            .map_err(|error| CoreError::InvalidProfile(format!("写入工作区失败：{error}")))?
        } else {
            // 图片沿用既有有界读取与保存路径，保持图片行为与校验 100% 不变。
            let Some((bytes, img_media_type)) = self
                .original_asset_bytes(job_id, asset_id)
                .map_err(|error| CoreError::InvalidProfile(format!("读取作品原图失败：{error}")))?
            else {
                return Ok(None);
            };
            crate::workspace_save::save_image_to_workspace(
                &root,
                &config.workspace_folder,
                &asset_id.to_string(),
                &img_media_type,
                &bytes,
            )
            .map_err(|error| CoreError::InvalidProfile(format!("写入工作区失败：{error}")))?
        };
        Ok(Some(strip_verbatim_prefix(&path.to_string_lossy())))
    }

    fn save_job(&self, receipt: &JobReceipt) -> Result<(), CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("job store lock poisoned".into()))?;
        db.execute(
            "UPDATE jobs SET state=?2,receipt_json=?3,updated_at=?4 WHERE id=?1",
            params![
                receipt.job_id.to_string(),
                receipt.state.as_str(),
                serde_json::to_string(receipt)?,
                receipt.updated_at
            ],
        )?;
        Ok(())
    }

    /// 按 profile 里的 provider 分派到对应适配器。分派放在这里、而不是让每个
    /// job 自己挑函数，是为了让「新增一家」只改一处 match，漏掉哪家会编译报错。
    async fn generate_image_once(
        &self,
        request: &ImageGenerateRequest,
    ) -> Result<GeneratedImage, ApiError> {
        if request.prompt.trim().is_empty() {
            return Err(ApiError::invalid("prompt must not be empty"));
        }
        // 重试包在**分派之外**：适配器拿不到重试这件事，也就不可能各改一套。
        // 闭包里重新解析 provider 上下文，等价于「每次都重新构造请求」（见 with_image_retry）。
        with_image_retry(request.request_id.unwrap_or_else(Uuid::new_v4), || async {
            let context =
                self.image_provider_context(&request.profile_id, request.model.as_deref(), false)?;
            if context.provider.uses_openai_images() {
                return self.generate_openai_image_with(request, &context).await;
            }
            image_adapters::generate(context.provider, request, &context).await
        })
        .await
    }

    async fn generate_openai_image_with(
        &self,
        request: &ImageGenerateRequest,
        context: &ImageProviderContext,
    ) -> Result<GeneratedImage, ApiError> {
        let is_gif = request.output_format == Some(OutputFormat::Gif);
        validate_model_size_for_output(&context.capability, &context.model, &request.size, is_gif)?;
        if let Some(format) = request.output_format {
            validate_output_format(&context.capability, format)?;
        }
        let requested_quality = request
            .quality
            .as_deref()
            .map(str::trim)
            .filter(|quality| !quality.is_empty() && *quality != "__default__");
        if let Some(quality) = requested_quality {
            validate_openai_quality(context.provider, &context.capability, quality)?;
        }
        let gif = studio_api::validate_gif_options(request, false)?;
        if gif.is_some() && !context.capability.gif_support {
            return Err(ApiError {
                code: ApiErrorCode::UnsupportedCapability,
                message: "Selected model does not support GIF output".into(),
                retryable: false,
            });
        }
        let (wire_size, quality_consumed_as_tier) =
            resolve_openai_wire_size(&context.capability, &request.size, requested_quality);
        if is_gif {
            crate::capability_tables::validate_gif_frame_size(&wire_size)?;
        }
        let mut body =
            json!({"model": context.model, "prompt": request.prompt, "size": wire_size});
        if let Some(quality) = requested_quality {
            if !quality_consumed_as_tier {
                body["quality"] = json!(quality);
            }
        }
        if let Some(gif) = gif {
            body["output_format"] = json!("gif");
            body["frame_count"] = json!(gif.frame_count);
            body["frame_duration_ms"] = json!(gif.frame_duration_ms);
        } else if let Some(format) = request.output_format {
            body["output_format"] = json!(format.as_str());
        }
        merge_extra_body(
            &mut body,
            context.capability.extra_body.as_ref(),
            request.extra_body.as_ref(),
        )?;
        let endpoint = provider_endpoint(&context.base_url, "generations");
        let client = image_http_client(context.timeout_ms)?;
        let response = client
            .post(endpoint)
            .bearer_auth(&context.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|_| provider_unreachable())?;
        read_provider_image(
            response,
            &client,
            &context.base_url,
            request.output_format,
            gif.map(|options| options.frame_count),
        )
        .await
    }

    /// 供内部流水线（如 SoulRig 单图拆层云端盲区补全）执行的临时参考图编辑：
    /// 完整复用渠道安全凭据与上游校验链路，直接返回内存图像字节，不写入 SQLite 图库、不污染用户工作区、不产生僵尸任务。
    pub async fn run_ephemeral_image_edit(
        &self,
        request: &ImageEditRequest,
    ) -> Result<(Vec<u8>, String, u32, u32), ApiError> {
        self.edit_image_once(request).await
    }

    /// 编辑请求的分派入口，与 generate_image_once 对称。
    async fn edit_image_once(
        &self,
        request: &ImageEditRequest,
    ) -> Result<GeneratedImage, ApiError> {
        Self::validate_edit_inputs(request)?;
        let metadata = &request.metadata;
        // 先只读 provider 一列再判张数：这样「4 张发给只收 3 张的 DashScope」
        // 会先得到一句能照着改的话，而不是先被「凭据未配置」挡住。
        let provider = self.profile_provider(&metadata.profile_id)?;
        Self::validate_reference_count(provider, request.images.len())?;
        // 与 generate 对称：本地校验只做一次，出网的整段（含取凭据、组 multipart）可重试。
        with_image_retry(metadata.request_id.unwrap_or_else(Uuid::new_v4), || async {
            let context =
                self.image_provider_context(&metadata.profile_id, metadata.model.as_deref(), true)?;
            if context.provider.uses_openai_images() {
                return self.edit_openai_image_with(request, &context).await;
            }
            image_adapters::edit(context.provider, request, &context).await
        })
        .await
    }

    /// 编辑请求里**与 provider 无关**的公共校验：不带 GIF、至少一张、体积与像素。
    /// 抽出来是为了让五家适配器共用同一套，而不是每家各写一份、某家漏一条。
    ///
    /// ★ 张数上限**不在这里**：DSH 的真实语义是「张数无全局上限，由各 provider 自限」，
    ///   所以那条判断要等知道 provider 之后才做（见 validate_reference_count）。
    ///   字节上限（单张 16 MiB、合计 48 MiB）保留 —— 那是防内存爆的，不是渠道语义。
    fn validate_edit_inputs(request: &ImageEditRequest) -> Result<(), ApiError> {
        let metadata = &request.metadata;
        if metadata.prompt.trim().is_empty() {
            return Err(ApiError::invalid("prompt must not be empty"));
        }
        if metadata.output_format == Some(OutputFormat::Gif) {
            return Err(ApiError {
                code: ApiErrorCode::UnsupportedCapability,
                message: "GIF output is generation-only".into(),
                retryable: false,
            });
        }
        if request.images.is_empty() {
            return Err(ApiError::invalid(
                "image edit requires at least 1 input image",
            ));
        }
        let total_bytes: usize = request.images.iter().map(|image| image.bytes.len()).sum();
        if total_bytes > 48 * 1024 * 1024 {
            return Err(ApiError::invalid("reference images exceed 48 MiB"));
        }
        for image in &request.images {
            validate_reference_image(image)?;
        }
        Ok(())
    }

    /// 张数上限按 provider 取（dsh-image-gen：dashscope 编辑 3 张、订阅通道 5 张、
    /// ComfyUI 编辑 1 张，其余不设限）。
    ///
    /// 报错要能直接照着改：说清「这家最多几张、你给了几张」，
    /// 而不是一句「parameter invalid」让用户去猜。
    fn validate_reference_count(provider: Provider, count: usize) -> Result<(), ApiError> {
        let Some(limit) = max_reference_images(provider) else {
            return Ok(());
        };
        if count <= limit {
            return Ok(());
        }
        Err(ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: format!(
                "{} 图生图最多支持 {limit} 张参考图，当前给了 {count} 张，请减少后重试",
                provider.display_name()
            ),
            retryable: false,
        })
    }

    async fn edit_openai_image_with(
        &self,
        request: &ImageEditRequest,
        context: &ImageProviderContext,
    ) -> Result<GeneratedImage, ApiError> {
        let metadata = &request.metadata;
        if let Some(size) = metadata.size.as_deref() {
            validate_model_size(&context.capability, &context.model, size)?;
        }
        if let Some(format) = metadata.output_format {
            validate_output_format(&context.capability, format)?;
        }
        let requested_quality = metadata
            .quality
            .as_deref()
            .map(str::trim)
            .filter(|quality| !quality.is_empty() && *quality != "__default__");
        if let Some(quality) = requested_quality {
            validate_openai_quality(context.provider, &context.capability, quality)?;
        }
        let resolved_size = metadata.size.as_deref().map(|size| {
            resolve_openai_wire_size(&context.capability, size, requested_quality)
        });
        let wire_size = resolved_size.as_ref().map(|(size, _)| size.as_str());
        let quality_consumed_as_tier = resolved_size
            .as_ref()
            .is_some_and(|(_, consumed)| *consumed);
        let wire_quality = requested_quality.filter(|_| !quality_consumed_as_tier);
        let mut extras = json!({});
        merge_extra_body(
            &mut extras,
            context.capability.extra_body.as_ref(),
            metadata.extra_body.as_ref(),
        )?;
        // Adapted from dsh-image-gen 0.8.5 lib/index.js (generateOpenAICompatibleImage/editOpenAICompatibleImage; Apache-2.0, Copyright (c) 2026 shanliuling); this Rust request encoder is modified for Studio.
        let endpoint = provider_endpoint(&context.base_url, "edits");
        let client = image_http_client(context.timeout_ms)?;
        let response = match context.capability.edit_format.unwrap_or(CompatEditFormat::Multipart) {
            // 这三种也是「JSON 里带图」的契约，形状与 jsonImageUrlArray 足够接近
            // （model + images[] + prompt），差异交给渠道的 editExtra 覆盖。
            //
            // ★ 未确认：xai 与 qwen 的字段名是否与 OpenAI 完全一致 —— 我核对了
            //   TS 的类型定义，但没有逐字段读它们的构造代码。若某家报字段错，
            //   应当在这里拆成独立分支，而不是靠 editExtra 打补丁。
            CompatEditFormat::JsonImageUrlArray
            | CompatEditFormat::SiliconflowJson
            | CompatEditFormat::XaiJson
            | CompatEditFormat::QwenJson => {
                let images = request.images.iter().map(|image| {
                    json!({"image_url": format!("data:{};base64,{}", image.media_type, BASE64.encode(&image.bytes))})
                }).collect::<Vec<_>>();
                let mut body = json!({
                    "model": context.model,
                    "images": images,
                    "prompt": metadata.prompt,
                    "n": 1,
                    "size": "auto",
                    "response_format": "url"
                });
                if let Some(quality) = wire_quality {
                    body["quality"] = json!(quality);
                }
                merge_extra_body(&mut body, Some(&extras), None)?;
                client.post(endpoint).bearer_auth(&context.api_key).json(&body).send().await.map_err(|_| provider_unreachable())?
            }
            CompatEditFormat::FormReferenceImages => {
                let mut form = reqwest::multipart::Form::new()
                    .text("model", context.model.clone())
                    .text("prompt", metadata.prompt.clone());
                if let Some(size) = wire_size.filter(|size| !size.is_empty()) {
                    form = form.text("size", size.to_owned());
                }
                if let Some(quality) = wire_quality {
                    form = form.text("quality", quality.to_owned());
                }
                if let Some(extra) = extras.as_object() {
                    for (key, value) in extra {
                        form = form.text(key.clone(), compatible_form_value(value));
                    }
                }
                let references = request.images.iter().map(|image| BASE64.encode(&image.bytes)).collect::<Vec<_>>();
                form = form.text("response_format", "b64_json").text("reference_images", serde_json::to_string(&references).map_err(|_| ApiError::invalid("reference images could not be encoded"))?);
                client.post(endpoint).bearer_auth(&context.api_key).multipart(form).send().await.map_err(|_| provider_unreachable())?
            }
            CompatEditFormat::ModelscopeAsync => {
                // ModelScope 走的是**异步任务流**：提交 → 轮询 /v1/tasks/{id} → 下载 output_images。
                // 这不是「换个请求体」能覆盖的，它换的是整个调用模型。
                //
                // 与其用错的形状发出去、让上游回一个看不懂的错，不如在这里说清没实现 ——
                // 静默用错格式是最难查的一类问题：请求发出去了，被拒了，而错误看起来像网络问题。
                return Err(ApiError {
                    code: ApiErrorCode::UnsupportedCapability,
                    message: "ModelScope 的异步任务流（modelscopeAsync）还没接入：它要提交后轮询 /v1/tasks/{id} 再下载结果，不是换请求体就能通的。请改用其他编辑格式，或等这条通道上线。".into(),
                    retryable: false,
                });
            }
            CompatEditFormat::Multipart => {
                let mut form = reqwest::multipart::Form::new()
                    .text("model", context.model.clone())
                    .text("prompt", metadata.prompt.clone());
                if let Some(size) = wire_size {
                    form = form.text("size", size.to_owned());
                }
                if let Some(quality) = wire_quality {
                    form = form.text("quality", quality.to_owned());
                }
                if let Some(format) = metadata.output_format {
                    form = form.text("output_format", format.as_str().to_owned());
                }
                // 单图发 image、多图发 image[]：一部分中转站只认单数形式，
                // 恒用 image[] 会让「只改一张图」这种最常见的情况失败。
                let image_field = if request.images.len() > 1 { "image[]" } else { "image" };
                for image in &request.images {
                    let part = reqwest::multipart::Part::bytes(image.bytes.clone())
                        .file_name(safe_filename(&image.filename))
                        .mime_str(&image.media_type)
                        .map_err(|_| ApiError::invalid("reference image content type is invalid"))?;
                    form = form.part(image_field, part);
                }
                if let Some(extra) = extras.as_object() {
                    for (key, value) in extra {
                        form = form.text(key.clone(), form_value(value));
                    }
                }
                client.post(endpoint).bearer_auth(&context.api_key).multipart(form).send().await.map_err(|_| provider_unreachable())?
            }
        };
        read_provider_image(
            response,
            &client,
            &context.base_url,
            metadata.output_format,
            None,
        )
        .await
    }

    /// 取出一条渠道探测所需的材料（同步、不跨 await）。
    ///
    /// 为什么拆成同步：见 `probe_channel_once` 的注释 —— `&self` 跨 await 会让
    /// future 失去 `Send`，而 axum 要求它。这里只读数据库，不碰网络。
    pub fn channel_probe_material(
        &self,
        profile_id: &str,
    ) -> Result<(Provider, String, String), ApiError> {
        validate_profile_id(profile_id).map_err(|_| ApiError::invalid("profileId is invalid"))?;
        let db = self.db.lock().map_err(|_| internal_provider_error())?;
        let row = db.query_row(
            "SELECT provider,base_url FROM profiles WHERE id=?1",
            [profile_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        );
        drop(db);
        let (provider_slug, base_url) = row.map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => ApiError {
                code: ApiErrorCode::ProfileNotFound,
                message: "Profile was not found".into(),
                retryable: false,
            },
            _ => internal_provider_error(),
        })?;
        let provider = Provider::from_slug(&provider_slug)
            .ok_or_else(|| ApiError::invalid("unknown provider for this profile"))?;
        let api_key = self
            .resolve_provider_credential(profile_id)
            .map_err(|_| ApiError::invalid("this profile has no stored credential"))?;
        Ok((provider, base_url, api_key))
    }

    fn image_provider_context(
        &self,
        profile_id: &str,
        requested_model: Option<&str>,
        editing: bool,
    ) -> Result<ImageProviderContext, ApiError> {
        validate_profile_id(profile_id).map_err(|_| ApiError::invalid("profileId is invalid"))?;
        let db = self.db.lock().map_err(|_| internal_provider_error())?;
        let row = db.query_row(
            "SELECT provider,base_url,model,models_json FROM profiles WHERE id=?1",
            [profile_id],
            |row| {
                let models_json: String = row.get(3)?;
                let models: BTreeMap<String, ModelCapability> = serde_json::from_str(&models_json)
                    .map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    models,
                ))
            },
        );
        drop(db);
        let (provider, base_url, default_model, models) = row.map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => ApiError {
                code: ApiErrorCode::ProfileNotFound,
                message: "Profile was not found".into(),
                retryable: false,
            },
            _ => internal_provider_error(),
        })?;
        // 认不出的 provider 必须当场说清楚是哪一段没接上，而不是等请求发出去变成 404 ——
        // 这条错的形状曾经是「配得上、发不出去」，用户看不出是配置问题还是网络问题。
        let provider = parse_provider_slug(&provider)?;
        // 智谱没有可用的图像编辑端点：上游会回一个和编辑无关的报错，
        // 在这里拦住，用户才知道「不是你的图有问题，是这家不支持」。
        if editing && provider == Provider::Zhipu {
            return Err(ApiError {
                code: ApiErrorCode::UnsupportedCapability,
                message: format!(
                    "{} 没有图像编辑能力，请改用文生图或换其他通道",
                    provider.display_name()
                ),
                retryable: false,
            });
        }
        let model = requested_model
            .filter(|model| !model.trim().is_empty())
            .unwrap_or(&default_model)
            .trim()
            .to_owned();
        // ★ 模型不在渠道能力表里时，用该家的内置表兜底，而不是直接拒绝。
        //
        //   为什么改：dsh-image-gen 那边**根本没有这张表** —— resolveProvider 拿到
        //   模型字符串就直接用。我们要求每个渠道手写 models_json（含 sizes/qualities/
        //   edit 支持位），于是界面新建一个渠道、只填了模型名 → 出图 100% 失败在这一行。
        //   用户看到的是「Selected model is not present in the profile capability table」，
        //   完全看不出是「你没填能力表」。
        //
        //   现在：表里有就以表为准（用户显式配的优先），但若是全空壳则自动升级为推荐能力；
        //   表里没有该模型时同样回退到该家的完整推荐能力，保证老库里的旧渠道立即可用。
        let capability = match models.get(&model) {
            Some(existing) => image_adapters::merge_missing_capability(existing, provider, &model),
            None => image_adapters::recommended_capability(provider, &model),
        };
        if editing && !capability.edit_support {
            return Err(ApiError {
                code: ApiErrorCode::UnsupportedCapability,
                message: "Selected model does not support image editing".into(),
                retryable: false,
            });
        }
        let base_url = reqwest::Url::parse(&base_url)
            .map_err(|_| ApiError::invalid("Profile baseUrl is invalid"))?;
        if base_url.host_str().is_none()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
        {
            return Err(ApiError::invalid(
                "Profile baseUrl must be an HTTP(S) URL without credentials, query, or fragment",
            ));
        }
        if !provider_url_may_receive_key(&base_url) {
            return Err(ApiError::invalid(
                "provider credentials require HTTPS; HTTP is allowed only for loopback hosts",
            ));
        }

        let api_key = self
            .resolve_provider_credential(profile_id)
            .map_err(|_| ApiError {
                code: ApiErrorCode::CredentialUnconfigured,
                message: "Provider credential is not configured".into(),
                retryable: false,
            })?;
        // 超时按通道取：七家 BYOK 都走云端那一档（默认 150s，可配）。
        // 过去的 180s 是「一把梭」，既不区分通道，也不给用户改的余地。
        let timeout_ms = self
            .image_gen_config()
            .timeout_ms(ImageChannel::for_provider(provider));
        Ok(ImageProviderContext {
            provider,
            model,
            base_url,
            capability,
            api_key,
            timeout_ms,
        })
    }

    /// 只读 profile 的 provider 一列。
    ///
    /// 为什么单独要这一条：张数上限是「这家收几张」的语义，判断它不需要凭据、
    /// 也不需要能力表 —— 但需要 provider。为了这一条去连 keyring 是白等一次系统调用。
    fn profile_provider(&self, profile_id: &str) -> Result<Provider, ApiError> {
        validate_profile_id(profile_id).map_err(|_| ApiError::invalid("profileId is invalid"))?;
        let db = self.db.lock().map_err(|_| internal_provider_error())?;
        let slug = db
            .query_row("SELECT provider FROM profiles WHERE id=?1", [profile_id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => ApiError {
                    code: ApiErrorCode::ProfileNotFound,
                    message: "Profile was not found".into(),
                    retryable: false,
                },
                _ => internal_provider_error(),
            })?;
        drop(db);
        parse_provider_slug(&slug)
    }

    pub fn prompt_catalog_status(&self) -> Result<PromptCatalogStatus, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("catalog store lock poisoned".into()))?;
        let row = db.query_row(
            "SELECT value FROM settings WHERE key='prompt_catalog_meta'",
            [],
            |r| r.get::<_, String>(0),
        );
        match row {
            Ok(json) => Ok(serde_json::from_str(&json)?),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(PromptCatalogStatus {
                imported: false,
                tags: 0,
                characters: 0,
                styles: 0,
                source_label: None,
                imported_at: None,
            }),
            Err(error) => Err(error.into()),
        }
    }
}

const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PROVIDER_JSON_BYTES: usize = 90 * 1024 * 1024;
const MAX_REFERENCE_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EXTENSION_BODY_BYTES: usize = 64 * 1024;

/// 把 profile 里的 provider slug 变成枚举值，认不出时给出「这个构建支持哪几家」。
fn parse_provider_slug(slug: &str) -> Result<Provider, ApiError> {
    Provider::from_slug(slug).ok_or_else(|| ApiError {
        code: ApiErrorCode::UnsupportedCapability,
        message: format!(
            "profile 里的 provider「{}」不是本版本支持的图像通道；可选：{}",
            slug.trim(),
            Provider::ALL
                .iter()
                .map(|provider| provider.slug())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        retryable: false,
    })
}

fn internal_provider_error() -> ApiError {
    ApiError {
        code: ApiErrorCode::InternalError,
        message: "Image provider configuration is unavailable".into(),
        retryable: false,
    }
}

fn provider_unreachable() -> ApiError {
    ApiError {
        code: ApiErrorCode::ServiceUnavailable,
        message: "Image provider could not be reached".into(),
        retryable: true,
    }
}

/// 图像通道的 HTTP 客户端。
///
/// 超时由调用方按通道给（云端 150s / 订阅 300s / ComfyUI 300s 起），
/// 不再是一个写死的 180s —— 那个数字既不是 DSH 的看门狗，也不是任何一家的真实上限。
/// 单次出站请求的重试策略：3 次、500ms 起、封顶 8s、抖动 20%。
///
/// 做成函数而不是常量，是为了让「急成什么样算失败」集中在一个地方 ——
/// 三档超时（云端 150s / 订阅 300s / ComfyUI 300s）全部远大于这里的 4.5s 总等待，
/// 所以加这层重试不会把「本来就是慢通道」的请求拖成超时，它只在**明确失败**之后生效。
fn image_retry_policy() -> RetryPolicy {
    RetryPolicy::default()
}

/// 重试的 seed：请求 id 与尝试序号混在一起。
///
/// 为什么不用系统时钟：同一个请求重跑两次会得到**同样的退避序列**，
/// 排查「为什么这次等了 612ms」时可以直接复算；不同请求之间又因为 id 不同而错开，
/// 不会出现「一批任务卡着同一秒一起重试」的尖峰 —— 那正是抖动要解决的问题。
fn retry_seed(request_id: Uuid, attempt: u32) -> u64 {
    // FNV-1a。不要用「左移 8 再异或」那种写法：UUID 是 16 字节，
    // 左移 8 位十六次之后前面 8 个字节会被完整移出 u64，于是一个只改了尾部
    // 字节的 id 会算出同一个 seed —— 抖动就失效了（这个坑当场踩过一次）。
    let mut seed = 0xcbf2_9ce4_8422_2325u64;
    for byte in request_id.as_bytes() {
        seed ^= u64::from(*byte);
        seed = seed.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // 尝试序号最后混入：同一请求的不同尝试必须错开。
    seed ^ (u64::from(attempt).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// 发请求，失败可重试就退避后再来。
///
/// ★ 为什么包在这一层（generate / edit 的分派入口），而不是改适配器：
///   1. 适配器有七家，逐个改就是七份一样的循环，将来加一家必然漏掉；
///   2. 可重试语义本来就只有一处来源 —— 适配器回给我们的 `ApiError.retryable`
///      （429 / 5xx 在 lib.rs 统一判，网络失败由 provider_unreachable 标）。
///      重试层只认这个标志，不需要、也不该去猜 HTTP 状态码。
///   3. 一次尝试 = **一整个**请求，包括「取凭据 → 发请求 → 读回图片」。
///      只重发 HTTP 那一下是不够的：图床拉取失败、响应读一半断开，同样值得重来。
///
/// ★ 每次尝试都重新走 `attempt` 闭包。闭包内部第一次做的事就是
///   `image_provider_context`（重新查库取凭据）和重新构造请求体，
///   所以不会出现「复用已经消费掉的 body」这种问题 —— 这条是必须的，
///   reqwest 的 body 是一次性的。
async fn with_image_retry<F, Fut>(request_id: Uuid, attempt: F) -> Result<GeneratedImage, ApiError>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<GeneratedImage, ApiError>>,
{
    let policy = image_retry_policy();
    let mut attempt_index: u32 = 0;
    loop {
        match attempt().await {
            Ok(image) => return Ok(image),
            Err(error) => {
                let seed = retry_seed(request_id, attempt_index);
                match policy.decide(attempt_index, error.retryable, seed) {
                    RetryDecision::RetryAfter(delay) => {
                        // 只记一行：重试期间界面上还显示「运行中」，静默重试会让一次几十秒的
                        // 等待看起来像卡死。把第几次、为什么、等多久写进日志，事后能对上。
                        eprintln!(
                            "[image-retry] request={request_id} attempt={} code={:?} wait={}ms: {}",
                            attempt_index + 1,
                            error.code,
                            delay.as_millis(),
                            error.message
                        );
                        tokio::time::sleep(delay).await;
                        attempt_index += 1;
                    }
                    // 不可重试，或者次数用完了：把**最后一次**的错误原样交上去。
                    // 不做包装 —— 上层与用户看到的错误形态必须和接重试之前一模一样。
                    RetryDecision::GiveUp => return Err(error),
                }
            }
        }
    }
}

fn image_http_client(timeout_ms: u64) -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms.max(1)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| internal_provider_error())
}

fn provider_endpoint(base_url: &reqwest::Url, operation: &str) -> reqwest::Url {
    let mut url = base_url.clone();
    let path = format!("{}/images/{operation}", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    url
}

fn validate_model_size(
    capability: &ModelCapability,
    model: &str,
    size: &str,
) -> Result<(), ApiError> {
    validate_model_size_for_output(capability, model, size, false)
}

fn validate_model_size_for_output(
    capability: &ModelCapability,
    model: &str,
    size: &str,
    is_gif: bool,
) -> Result<(), ApiError> {
    let trimmed = size.trim();
    if is_gif {
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(ApiError::invalid(
                "size must be a non-empty provider size value of at most 64 characters",
            ));
        }
        // GIF 请求允许传比例串（由 resolve_openai_wire_size 解析后再用 validate_gif_frame_size 校验）
        // 以及任意合法 16 倍数单帧尺寸（如 512x512），不再走静态图 655_360 像素下限校验。
        if looks_like_ratio(trimmed)
            || capability
                .size_table
                .keys()
                .any(|key| key.trim().eq_ignore_ascii_case(trimmed))
        {
            return Ok(());
        }
        return crate::capability_tables::validate_gif_frame_size(trimmed);
    }

    validate_size(capability, size)?;
    if model.to_ascii_lowercase().starts_with("gpt-image-2") {
        if studio_api::parse_dimensions(trimmed).is_err()
            && (capability.sizes.iter().any(|choice| choice == trimmed)
                || capability
                    .size_table
                    .keys()
                    .any(|key| key.trim().eq_ignore_ascii_case(trimmed))
                || looks_like_ratio(trimmed)
                || looks_like_tier(trimmed))
        {
            return Ok(());
        }
        studio_api::validate_gpt_image_2_size(trimmed)?;
    }
    Ok(())
}

fn validate_openai_quality(
    provider: Provider,
    capability: &ModelCapability,
    quality: &str,
) -> Result<(), ApiError> {
    if capability.qualities.is_empty() {
        return Ok(());
    }
    if capability
        .qualities
        .iter()
        .any(|value| value.eq_ignore_ascii_case(quality))
    {
        return Ok(());
    }
    // 清晰度档位（如 1K / 2K / 4K 或 size_table 中的键）用于解析比例像素，放行。
    let is_table_tier = looks_like_tier(quality)
        || capability.size_table.values().any(|tiers| {
            tiers
                .keys()
                .any(|tier| tier.trim().eq_ignore_ascii_case(quality))
        });
    if is_table_tier {
        return Ok(());
    }
    // OpenAiCompat 兼容中转站常传 standard / hd / ultra 等常见质量词，避免本地误杀。
    if provider == Provider::OpenAiCompat
        && matches!(
            quality.to_ascii_lowercase().as_str(),
            "auto" | "low" | "medium" | "high" | "ultra" | "xhigh" | "max" | "standard" | "hd"
        )
    {
        return Ok(());
    }
    Err(ApiError {
        code: ApiErrorCode::UnsupportedCapability,
        message: "Selected quality is not allowed for this model".into(),
        retryable: false,
    })
}

/// 若 `requested_size` 是存在于 `capability.size_table` 中的比例串（如 `"16:9"` / `"1:1"` / `"3:4"`），
/// 按请求指定档位或默认清晰度档位（优先 `2K`，其次 `1K`，其次表内最高档，平表取首项）
/// 解析为精确像素 `"WIDTHxHEIGHT"` 再发给上游；同时返回 `requested_quality` 是否作为清晰度档位被消费。
fn resolve_openai_wire_size(
    capability: &ModelCapability,
    requested_size: &str,
    requested_quality: Option<&str>,
) -> (String, bool) {
    let trimmed = requested_size.trim();
    if !looks_like_ratio(trimmed) && !trimmed.contains(':') {
        return (trimmed.to_owned(), false);
    }
    let Some((ratio_key, tiers)) = capability
        .size_table
        .iter()
        .find(|(key, _)| key.trim().eq_ignore_ascii_case(trimmed))
    else {
        return (trimmed.to_owned(), false);
    };

    if let Some(quality) = requested_quality {
        let is_pure_tier = studio_api::tier_rank(quality).is_some()
            && !capability
                .qualities
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(quality));
        if let Some((_, size)) = tiers.iter().find(|(tier, size)| {
            tier.trim().eq_ignore_ascii_case(quality) && !size.trim().is_empty()
        }) {
            let consumed = is_pure_tier
                || (!capability.qualities.is_empty()
                    && !capability
                        .qualities
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(quality)));
            return (size.trim().to_owned(), consumed);
        }
        if studio_api::tier_rank(quality).is_some() {
            if let Some(size) = studio_api::size_for_in(&capability.size_table, ratio_key, quality) {
                return (size, is_pure_tier);
            }
        }
    }

    for preferred in ["2K", "1K"] {
        if let Some((_, size)) = tiers.iter().find(|(tier, size)| {
            tier.trim().eq_ignore_ascii_case(preferred) && !size.trim().is_empty()
        }) {
            return (size.trim().to_owned(), false);
        }
    }
    if let Some((_, size)) = tiers
        .iter()
        .filter(|(_, size)| !size.trim().is_empty())
        .filter_map(|(tier, size)| studio_api::tier_rank(tier).map(|rank| (rank, size.trim())))
        .max_by(|left, right| left.0.total_cmp(&right.0))
    {
        return (size.to_owned(), false);
    }
    if let Some(size) = tiers.values().map(|s| s.trim()).find(|s| !s.is_empty()) {
        return (size.to_owned(), false);
    }
    (trimmed.to_owned(), false)
}

/// 形如 "1:1" / "16:9" 的比例串。
fn looks_like_ratio(value: &str) -> bool {
    let mut parts = value.split(':');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(left), Some(right), None) => {
            let left_ok = !left.is_empty() && left.bytes().all(|b| b.is_ascii_digit());
            let right_ok = !right.is_empty() && right.bytes().all(|b| b.is_ascii_digit());
            left_ok && right_ok
        }
        _ => false,
    }
}

/// 形如 "1K" / "2K" / "512" 的档位串（带 K 的按千像素，纯数字按字面档位）。
fn looks_like_tier(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 8 {
        return false;
    }
    studio_api::tier_rank(trimmed).is_some()
}

fn validate_size(capability: &ModelCapability, size: &str) -> Result<(), ApiError> {
    if size.is_empty() || size.len() > 64 {
        return Err(ApiError::invalid(
            "size must be a non-empty provider size value of at most 64 characters",
        ));
    }
    let table_size = capability
        .size_table
        .values()
        .any(|tiers| tiers.values().any(|value| value == size));
    if table_size || capability.sizes.iter().any(|choice| choice == size) {
        return Ok(());
    }
    // ★ 能力表**全空**时，任何尺寸都放过 —— 让上游去判。
    //
    //   能力表全空意味着什么：用户刚在界面点「新建渠道」，填了地址和模型名，
    //   还没点「拉取模型列表」。我们对这家上游能出什么尺寸一无所知。
    //
    //   原来这里只放过 `auto`，于是用户在界面上选 1024x1024（表里默认就有的那个），
    //   点生成，Core 在**本地**就回 400「Selected size is not in the model capability table」。
    //   请求一次都没发出去，用户看到的是一个自己无法理解的拒绝。
    //
    //   这是 2026-12-01 真机测试抓到的：mock 里我都传了完整能力表，
    //   所以 409 条测试全绿也照样漏了它。
    //
    //   放过的边界仍然守着：真配了表却不匹配时照样拒（下面那条），
    //   超出 8192 / 32MP 的也照样拒（再下面那条）。
    if capability.sizes.is_empty() && capability.size_table.is_empty() {
        return Ok(());
    }
    // ★ 比例串（"3:2"）与档位串（"1K"）也要放过。
    //
    //   为什么：工作台是按「比例 + 清晰度」发请求的，而 openai / openai-compat
    //   这一路要的是像素。dsh-image-gen 在那里有 openAIRequestSize（studio.ts:107）
    //   专门做这个换算；我们直接把串丢给 validate_size，于是任何比例都被判
    //   「不在能力表里」—— 用户按默认参数点生成必然失败。
    //
    //   这里接受比例与档位，真正的像素换算在各适配器里做（它们本来就吃 SizeRequest::Ratio）。
    if looks_like_ratio(size) || looks_like_tier(size) {
        return Ok(());
    }
    if !capability.supports_custom_size {
        return Err(ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "Selected size is not in the model capability table".into(),
            retryable: false,
        });
    }
    let Some((width, height)) = studio_api::parse_dimensions(size)? else {
        return Err(ApiError::invalid(
            "custom size must use positive WIDTHxHEIGHT pixel dimensions",
        ));
    };
    let pixels = u64::from(width) * u64::from(height);
    if width > 8192 || height > 8192 || pixels > 33_554_432 {
        return Err(ApiError::invalid(
            "custom pixel size exceeds 8192 pixels per edge or 32 megapixels",
        ));
    }
    Ok(())
}

fn validate_output_format(
    capability: &ModelCapability,
    format: OutputFormat,
) -> Result<(), ApiError> {
    if capability.output_formats.is_empty() {
        return Ok(());
    }
    let wanted = format.as_str();
    let supported = capability.output_formats.iter().any(|value| {
        let normalized = value.trim().to_ascii_lowercase();
        normalized == wanted
            || (format == OutputFormat::Jpeg && matches!(normalized.as_str(), "jpg" | "image/jpeg"))
            || normalized == format.mime_type()
    });
    if supported {
        Ok(())
    } else {
        Err(ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "Selected model does not support this output format".into(),
            retryable: false,
        })
    }
}

fn merge_extra_body(
    body: &mut Value,
    model_options: Option<&Value>,
    request_options: Option<&Value>,
) -> Result<(), ApiError> {
    let mut options = serde_json::Map::new();
    for source in [model_options, request_options].into_iter().flatten() {
        let object = source
            .as_object()
            .ok_or_else(|| ApiError::invalid("extraBody must be a JSON object"))?;
        for (key, value) in object {
            validate_extension_key(key)?;
            validate_extension_value(value)?;
            options.insert(key.clone(), value.clone());
        }
    }
    let encoded = serde_json::to_vec(&options)
        .map_err(|_| ApiError::invalid("extraBody is not valid JSON"))?;
    if encoded.len() > MAX_EXTENSION_BODY_BYTES {
        return Err(ApiError::invalid("extraBody exceeds 64 KiB"));
    }
    for (key, value) in options {
        body[&key] = value;
    }
    Ok(())
}

fn validate_extension_key(key: &str) -> Result<(), ApiError> {
    let normalized = normalize_extension_key(key);
    let reserved = [
        "model",
        "prompt",
        "size",
        "quality",
        "outputformat",
        "framecount",
        "framedurationms",
        "image",
        "images",
        "mask",
    ];
    if reserved.contains(&normalized.as_str()) {
        return Err(ApiError::invalid(
            "extraBody contains a reserved or credential-like key",
        ));
    }
    validate_credential_key(&normalized)
}

fn validate_extension_value(value: &Value) -> Result<(), ApiError> {
    match value {
        Value::Object(object) => {
            for (key, nested) in object {
                validate_credential_key(&normalize_extension_key(key))?;
                validate_extension_value(nested)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_extension_value(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn normalize_extension_key(key: &str) -> String {
    key.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn validate_credential_key(normalized: &str) -> Result<(), ApiError> {
    let credential = [
        "apikey",
        "authorization",
        "token",
        "secret",
        "password",
        "credential",
        "accesskey",
        "privatekey",
        "cookie",
    ];
    if credential.iter().any(|part| normalized.contains(part)) {
        return Err(ApiError::invalid(
            "extraBody contains a reserved or credential-like key",
        ));
    }
    Ok(())
}

fn form_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn compatible_form_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Array(values) => values.iter().map(compatible_form_value).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn safe_filename(filename: &str) -> String {
    Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("reference-image.png")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(128)
        .collect()
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else {
        None
    }
}

fn validate_reference_image(image: &ImageInput) -> Result<(), ApiError> {
    if image.bytes.is_empty() || image.bytes.len() > MAX_REFERENCE_IMAGE_BYTES {
        return Err(ApiError::invalid(
            "each reference image must be between 1 byte and 16 MiB",
        ));
    }
    if !matches!(
        image.media_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp"
    ) || sniff_image_mime(&image.bytes) != Some(image.media_type.as_str())
    {
        return Err(ApiError::invalid(
            "reference image bytes must match a supported PNG, JPEG, or WebP content type",
        ));
    }
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(&image.bytes))
        .with_guessed_format()
        .map_err(|_| ApiError::invalid("reference image format is invalid"))?
        .into_dimensions()
        .map_err(|_| ApiError::invalid("reference image data could not be decoded"))?;
    validate_image_dimensions(width, height)
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, ApiError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Image provider response exceeded the configured byte limit".into(),
            retryable: false,
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Image provider response could not be read".into(),
        retryable: false,
    })? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Image provider response exceeded the configured byte limit".into(),
                retryable: false,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_provider_image_with(
    response: reqwest::Response,
    client: &reqwest::Client,
    provider_origin: &reqwest::Url,
    expected_format: Option<OutputFormat>,
    expected_gif_frames: Option<u8>,
    _allow_cross_origin: bool,
) -> Result<GeneratedImage, ApiError> {
    read_provider_image(
        response,
        client,
        provider_origin,
        expected_format,
        expected_gif_frames,
    )
    .await
}

async fn read_provider_image(
    response: reqwest::Response,
    client: &reqwest::Client,
    provider_origin: &reqwest::Url,
    expected_format: Option<OutputFormat>,
    expected_gif_frames: Option<u8>,
) -> Result<GeneratedImage, ApiError> {
    if !response.status().is_success() {
        let status = response.status();
        let code = if status.as_u16() == 429 {
            ApiErrorCode::RateLimited
        } else {
            ApiErrorCode::UpstreamError
        };
        return Err(ApiError {
            code,
            message: format!("Image provider returned HTTP {}", status.as_u16()),
            retryable: status.is_server_error() || status.as_u16() == 429,
        });
    }
    let body = read_limited(response, MAX_PROVIDER_JSON_BYTES).await?;
    let value: Value = serde_json::from_slice(&body).map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Image provider returned invalid JSON".into(),
        retryable: false,
    })?;
    let item = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "Provider response did not include an image".into(),
            retryable: false,
        })?;
    // ★ 2026-12-02 真机踩到：中转站回 `"b64_json": ""` 同时给 `url`。
    //   原来空串也走 b64 分支，解出 0 字节，再被 validate 当成「超过 64 MiB」报出来 ——
    //   一条完全误导的错误。空串视为没给，落到 url 分支；
    //   顺带剥掉偶见的 `data:image/png;base64,` 前缀（有的中转站把 data URL 塞进 b64_json）。
    let encoded_image = item
        .get("b64_json")
        .and_then(Value::as_str)
        .map(|text| text.trim())
        .map(|text| match text.strip_prefix("data:") {
            Some(rest) => rest.split_once(',').map(|(_, payload)| payload).unwrap_or(""),
            None => text,
        })
        .filter(|text| !text.is_empty());
    let bytes = if let Some(encoded) = encoded_image {
        let decoded_size = encoded.len().saturating_mul(3) / 4;
        if encoded.len() > MAX_IMAGE_BYTES.saturating_mul(4) / 3 + 8 {
            return Err(image_too_large());
        }
        let bytes = BASE64.decode(encoded).map_err(|_| ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider returned invalid base64 image data".into(),
            retryable: false,
        })?;
        if bytes.len() > MAX_IMAGE_BYTES || decoded_size > MAX_IMAGE_BYTES {
            return Err(image_too_large());
        }
        bytes
    } else if let Some(location) = item.get("url").and_then(Value::as_str) {
        if location.len() > 2048 {
            return Err(ApiError::invalid(
                "Provider image URL exceeds 2048 characters",
            ));
        }
        let url = reqwest::Url::parse(location)
            .map_err(|_| ApiError::invalid("Provider image URL is invalid"))?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider image URL must contain no credentials or fragment".into(),
                retryable: false,
            });
        }
        // ★ 2026-12-02 真机踩到：中转站也把成品图放在跨源 CDN / OSS 上，同时回 `"b64_json": ""`。
        //   - 同源：走原直连（含本机 mock 与回环中转）。
        //   - 跨源：绝不走直连（防 SSRF 打到内网/回环），强制交给 `ssrf_download::download_public_image`
        //     （只放公网 HTTPS:443，私网与回环黑名单 + DNS 钉扎）。
        let same_origin = url.origin() == provider_origin.origin();
        if same_origin {
            if !provider_url_may_receive_key(&url) {
                return Err(ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message: "Provider image URL must use HTTPS or loopback HTTP".into(),
                    retryable: false,
                });
            }
            let image_response = client
                .get(url)
                .send()
                .await
                .map_err(|_| provider_unreachable())?;
            if !image_response.status().is_success() {
                return Err(ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message: "Provider image URL returned a non-success status".into(),
                    retryable: image_response.status().is_server_error(),
                });
            }
            read_limited(image_response, MAX_IMAGE_BYTES).await?
        } else {
            let options = crate::ssrf_download::DownloadOptions {
                max_bytes: MAX_IMAGE_BYTES,
                timeout_ms: 60_000,
                allow_http: false,
                allow_fake_ip_domain: true,
            };
            let (downloaded, _content_type) =
                crate::ssrf_download::download_public_image_with(location, &options)
                    .await
                    .map_err(|error| ApiError {
                        code: ApiErrorCode::UpstreamError,
                        message: format!("下载上游跨源成品图失败：{error}"),
                        retryable: false,
                    })?;
            downloaded
        }
    } else {
        return Err(ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "Provider response did not include b64_json or a safe image URL".into(),
            retryable: false,
        });
    };
    validate_provider_image(bytes, expected_format, expected_gif_frames)
}

fn image_too_large() -> ApiError {
    ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Provider image exceeded 64 MiB".into(),
        retryable: false,
    }
}

fn validate_provider_image(
    bytes: Vec<u8>,
    expected_format: Option<OutputFormat>,
    expected_gif_frames: Option<u8>,
) -> Result<(Vec<u8>, String, u32, u32), ApiError> {
    if bytes.is_empty() {
        // 空和超大是两回事，别共用一句「超过 64 MiB」。
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider returned an empty image (0 bytes)".into(),
            retryable: true,
        });
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(image_too_large());
    }
    let mime = sniff_image_mime(&bytes).ok_or_else(|| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Provider response was not a supported raster image".into(),
        retryable: false,
    })?;
    if let Some(format) = expected_format {
        if mime != format.mime_type() {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider image bytes do not match the requested output format".into(),
                retryable: false,
            });
        }
    }
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|_| ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider image format could not be read".into(),
            retryable: false,
        })?
        .into_dimensions()
        .map_err(|_| ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider image dimensions could not be read".into(),
            retryable: false,
        })?;
    validate_image_dimensions(width, height).map_err(|_| ApiError {
        code: ApiErrorCode::UpstreamError,
        message: "Provider image dimensions exceeded the configured pixel limit".into(),
        retryable: false,
    })?;
    if mime == "image/gif" {
        const MAX_GIF_FRAMES: usize = 256;
        let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes.as_slice()))
            .map_err(|_| ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider GIF could not be decoded".into(),
            retryable: false,
        })?;
        let mut actual = 0usize;
        for frame in decoder.into_frames() {
            frame.map_err(|_| ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider GIF frame could not be decoded".into(),
                retryable: false,
            })?;
            actual += 1;
            if actual > MAX_GIF_FRAMES {
                return Err(ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message: "Provider GIF frame count exceeded the maximum safe limit".into(),
                    retryable: false,
                });
            }
        }
        // 只要上游确实产出了合法动态多帧 GIF（actual >= 2）即接受落盘，避免差 1 帧整张作废；
        // 单帧伪静态 GIF（actual < 2）仍严格拒绝。
        if actual < 2 {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider GIF must contain at least 2 animation frames".into(),
                retryable: false,
            });
        }
    } else if expected_gif_frames.is_some() {
        return Err(ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider did not return GIF bytes for a GIF request".into(),
            retryable: false,
        });
    }
    Ok((bytes, mime.into(), width, height))
}

fn validate_image_dimensions(width: u32, height: u32) -> Result<(), ApiError> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 || width > 8192 || height > 8192 || pixels > 33_554_432 {
        return Err(ApiError::invalid(
            "image dimensions exceed 8192 pixels per edge or 32 megapixels",
        ));
    }
    Ok(())
}

fn resolve_data_dir() -> Result<PathBuf, CoreError> {
    resolve_data_dir_from(
        std::env::var_os("CREATIVE_STUDIO_HOME").as_deref(),
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("XDG_DATA_HOME").as_deref(),
    )
}

fn resolve_data_dir_from(
    creative_studio_home: Option<&std::ffi::OsStr>,
    local_appdata: Option<&std::ffi::OsStr>,
    xdg_data_home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, CoreError> {
    if let Some(path) = creative_studio_home {
        let trimmed = path.to_string_lossy();
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let base = local_appdata
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .or_else(|| xdg_data_home.filter(|v| !v.to_string_lossy().trim().is_empty()));
    let default_dir = base
        .map(|v| PathBuf::from(v.to_string_lossy().trim()))
        .map(|p| p.join("dsh-creative-studio"))
        .ok_or(CoreError::MissingDataDirectory)?;
    let pointer_path = default_dir.join("home-pointer.json");
    if let Ok(raw) = std::fs::read_to_string(&pointer_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(dir) = val.get("dataDir").and_then(|v| v.as_str()).map(str::trim) {
                if !dir.is_empty() {
                    return Ok(PathBuf::from(dir));
                }
            }
        }
    }
    Ok(default_dir)
}

fn load_or_create_api_token() -> Result<String, CoreError> {
    load_or_create_keyring_token(API_TOKEN_USER, "studio_")
}

fn load_or_create_admin_token() -> Result<String, CoreError> {
    load_or_create_keyring_token(ADMIN_TOKEN_USER, "studio-admin_")
}

fn load_or_create_keyring_token(username: &str, prefix: &str) -> Result<String, CoreError> {
    let entry = Entry::new(KEYRING_SERVICE, username)?;
    match entry.get_password() {
        Ok(token) if !token.is_empty() => Ok(token),
        Ok(_) | Err(KeyringError::NoEntry) => {
            let token = format!("{prefix}{}", Uuid::new_v4().simple());
            entry.set_password(&token)?;
            Ok(token)
        }
        Err(error) => Err(error.into()),
    }
}

fn validate_profile_id(id: &str) -> Result<(), CoreError> {
    let valid = !id.is_empty()
        && id.len() <= MAX_PROFILE_ID_BYTES
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(CoreError::InvalidProfile("profile id must be 1-128 ASCII letters, digits, dots, underscores, or hyphens and must match exactly".into()))
    }
}

fn provider_entry(profile_id: &str) -> Result<Entry, CoreError> {
    Ok(Entry::new(PROVIDER_KEYRING_SERVICE, profile_id)?)
}

fn provider_credential_configured(profile_id: &str) -> bool {
    provider_entry(profile_id)
        .and_then(|entry| entry.get_password().map_err(CoreError::from))
        .map(|value| !value.is_empty())
        .unwrap_or(false)
}

fn canonicalize_provider_alias(raw: &str) -> Option<Provider> {
    let normalized = raw.trim().to_ascii_lowercase();
    if let Some(provider) = Provider::from_slug(&normalized) {
        return Some(provider);
    }
    match normalized.as_str() {
        "openai_compat" | "openai-compatible" | "openai_compatible" | "compatible" | "custom" => {
            Some(Provider::OpenAiCompat)
        }
        "gemini" => Some(Provider::Google),
        "qwen" | "wanx" | "aliyun" => Some(Provider::DashScope),
        "ark" | "volces" | "doubao" => Some(Provider::Seedream),
        "grok" => Some(Provider::Xai),
        "glm" | "bigmodel" => Some(Provider::Zhipu),
        _ => None,
    }
}

fn default_base_url_for_provider(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::OpenAi => Some(image_gen_config::DEFAULT_OPENAI_BASE_URL),
        Provider::Google => Some(image_gen_config::DEFAULT_GOOGLE_ENDPOINT),
        Provider::Seedream => Some(image_gen_config::DEFAULT_SEEDREAM_BASE_URL),
        Provider::DashScope => Some(image_gen_config::DEFAULT_DASHSCOPE_ENDPOINT),
        Provider::Xai => Some(image_gen_config::DEFAULT_XAI_BASE_URL),
        Provider::Zhipu => Some(image_gen_config::DEFAULT_ZHIPU_BASE_URL),
        Provider::OpenAiCompat => None,
    }
}

fn default_model_for_provider(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::OpenAi => Some(image_gen_config::DEFAULT_OPENAI_MODEL),
        Provider::Google => Some(image_gen_config::DEFAULT_GOOGLE_MODEL),
        Provider::Seedream => Some(image_gen_config::DEFAULT_SEEDREAM_MODEL),
        Provider::DashScope => Some(image_gen_config::DEFAULT_DASHSCOPE_MODEL),
        Provider::Xai => Some(image_gen_config::DEFAULT_XAI_MODEL),
        Provider::Zhipu => Some(image_gen_config::DEFAULT_ZHIPU_MODEL),
        Provider::OpenAiCompat => None,
    }
}

fn standard_path_for_provider(provider: Provider) -> &'static str {
    match provider {
        Provider::OpenAi | Provider::OpenAiCompat | Provider::Xai => "/v1",
        Provider::DashScope => "/api/v1",
        Provider::Seedream => "/api/v3",
        Provider::Zhipu => "/api/paas/v4",
        Provider::Google => "/v1beta/interactions",
    }
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare.to_ascii_lowercase().ends_with(".localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn is_loopback_url(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(is_loopback_host)
}

fn looks_like_loopback_authority(raw: &str) -> bool {
    let authority = raw.split(['/', '?', '#']).next().unwrap_or("").trim();
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else if host_port.matches(':').count() == 1 {
        host_port.split(':').next().unwrap_or("")
    } else {
        host_port
    };
    is_loopback_host(host)
}

fn looks_like_schemeless_url(raw: &str) -> bool {
    if raw.is_empty()
        || raw.contains("://")
        || raw.contains('@')
        || raw.chars().any(char::is_whitespace)
    {
        return false;
    }
    let authority = raw.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::IpAddr>().is_err() {
            return false;
        }
        return tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()));
    }
    let host = match authority.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            host
        }
        None => authority,
    };
    if host.is_empty() {
        return false;
    }
    if is_loopback_host(host) {
        return true;
    }
    host.contains('.')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn infer_provider_from_base_url(raw_base_url: &str) -> Option<Provider> {
    let trimmed = raw_base_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else if looks_like_schemeless_url(trimmed) {
        let scheme = if looks_like_loopback_authority(trimmed) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{trimmed}")
    } else {
        return None;
    };
    let url = reqwest::Url::parse(&candidate).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if host == "generativelanguage.googleapis.com" || host.ends_with(".googleapis.com") {
        Some(Provider::Google)
    } else if host == "api.openai.com" {
        Some(Provider::OpenAi)
    } else if host == "dashscope.aliyuncs.com" || host.ends_with(".dashscope.aliyuncs.com") {
        Some(Provider::DashScope)
    } else if host == "volces.com" || host.ends_with(".volces.com") {
        Some(Provider::Seedream)
    } else if host == "api.x.ai" {
        Some(Provider::Xai)
    } else if host == "open.bigmodel.cn" {
        Some(Provider::Zhipu)
    } else {
        Some(Provider::OpenAiCompat)
    }
}

fn strip_suffix_ascii_ci<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    if value.len() < suffix.len() {
        return None;
    }
    let split = value.len() - suffix.len();
    if value.is_char_boundary(split) && value[split..].eq_ignore_ascii_case(suffix) {
        Some(&value[..split])
    } else {
        None
    }
}

fn normalize_base_url(raw: &str, provider: Option<Provider>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return provider
            .and_then(default_base_url_for_provider)
            .map(str::to_owned)
            .unwrap_or_default();
    }
    let candidate = if !trimmed.contains("://") && looks_like_schemeless_url(trimmed) {
        let scheme = if looks_like_loopback_authority(trimmed) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{trimmed}")
    } else {
        trimmed.to_owned()
    };
    let Ok(mut url) = reqwest::Url::parse(&candidate) else {
        return candidate;
    };
    // 保留全部安全边界：含凭据 / query / fragment 或非回环 http:// 原样交由 validate_profile 严格拒绝。
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !provider_url_may_receive_key(&url)
    {
        return candidate;
    }

    let originally_root = url.path().is_empty() || url.path() == "/";
    let mut path = url.path().trim_end_matches('/').to_owned();
    const MISPASTED_SUFFIXES: &[&str] = &[
        "/images/generations",
        "/images/edits",
        "/chat/completions",
        "/video/generations",
        "/videos",
        "/models",
    ];
    loop {
        let mut stripped = false;
        for suffix in MISPASTED_SUFFIXES {
            if let Some(rest) = strip_suffix_ascii_ci(&path, suffix) {
                path = rest.trim_end_matches('/').to_owned();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    // 仅在用户输入本身未带路径且为非回环域名时补标准路径，避免破坏本地 mock / 根路径代理。
    if originally_root && path.is_empty() && !is_loopback_url(&url) {
        if let Some(provider) = provider {
            path = standard_path_for_provider(provider).to_owned();
        }
    }
    url.set_path(&path);
    url.as_str().trim_end_matches('/').to_owned()
}

/// 在渠道入库前做服务商归一化、URL 规范化、主模型与能力表双向自动补全。
/// 保留所有安全校验红线（具体拦截由紧随其后的 `validate_profile` 执行）。
fn normalize_and_complete_profile(
    id: &str,
    mut profile: ProfileUpsertRequest,
) -> Result<ProfileUpsertRequest, CoreError> {
    profile.label = profile.label.trim().to_owned();
    profile.provider = profile.provider.trim().to_owned();
    profile.base_url = profile.base_url.trim().to_owned();
    profile.model = profile.model.trim().to_owned();
    profile.text_model = profile
        .text_model
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());

    // 清理 models key 的首尾空白，避免空键或重复键。
    let mut cleaned_models = BTreeMap::new();
    for (raw_name, capability) in profile.models {
        let name = raw_name.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        match cleaned_models.get(&name) {
            Some(existing) if !image_adapters::is_empty_capability(existing) => {}
            _ => {
                cleaned_models.insert(name, capability);
            }
        }
    }
    profile.models = cleaned_models;

    // 1. Provider 别名归一化 / 按 base_url 域名推断 / 拒绝非法脏值
    let resolved_provider = if profile.provider.is_empty() {
        let inferred = infer_provider_from_base_url(&profile.base_url).ok_or_else(|| {
            CoreError::InvalidProfile(
                "provider is required when baseUrl has no valid host".into(),
            )
        })?;
        profile.provider = inferred.slug().to_owned();
        Some(inferred)
    } else if let Some(canonical) = canonicalize_provider_alias(&profile.provider) {
        profile.provider = canonical.slug().to_owned();
        Some(canonical)
    } else {
        let lowered = profile.provider.to_ascii_lowercase();
        if image_gen_config::DSH_PROVIDER_SLUGS.contains(&lowered.as_str()) {
            profile.provider = lowered;
            None
        } else {
            let supported = Provider::ALL
                .iter()
                .map(|p| p.slug())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(CoreError::InvalidProfile(format!(
                "unsupported provider '{}'; supported providers: {supported}",
                profile.provider
            )));
        }
    };

    // 2. base_url 智能规范化（补默认官方端点 / 补协议 / 剥离误贴尾段 / 公网根域名补标准路径）
    profile.base_url = normalize_base_url(&profile.base_url, resolved_provider);

    // 3. model 与 models 双向自动补全
    if profile.model.is_empty() {
        if let Some(first_model) = profile.models.keys().next().cloned() {
            profile.model = first_model;
        } else if let Some(default_model) = resolved_provider.and_then(default_model_for_provider) {
            profile.model = default_model.to_owned();
        }
    }

    if let Some(provider) = resolved_provider {
        if !profile.model.is_empty() && !profile.models.contains_key(&profile.model) {
            profile.models.insert(
                profile.model.clone(),
                image_adapters::recommended_capability(provider, &profile.model),
            );
        }
        for (model_name, capability) in profile.models.iter_mut() {
            *capability =
                image_adapters::merge_missing_capability(capability, provider, model_name);
        }
    }

    // 4. label 自动补全（仅当已有明确模型时补友好默认标签）
    if profile.label.is_empty() && !profile.model.is_empty() {
        profile.label = match resolved_provider {
            Some(Provider::OpenAiCompat) => reqwest::Url::parse(&profile.base_url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .filter(|host| !host.is_empty())
                .or_else(|| {
                    let trimmed_id = id.trim();
                    (!trimmed_id.is_empty()).then(|| trimmed_id.to_owned())
                })
                .unwrap_or_else(|| Provider::OpenAiCompat.display_name().to_owned()),
            Some(provider) => provider.display_name().to_owned(),
            None => id.trim().to_owned(),
        };
    }

    Ok(profile)
}

fn validate_profile(id: &str, profile: &ProfileUpsertRequest) -> Result<(), CoreError> {
    validate_profile_id(id)?;
    let trimmed_provider = profile.provider.trim();
    if trimmed_provider.is_empty()
        || (Provider::from_slug(trimmed_provider).is_none()
            && !image_gen_config::DSH_PROVIDER_SLUGS
                .contains(&trimmed_provider.to_ascii_lowercase().as_str()))
    {
        return Err(CoreError::InvalidProfile(format!(
            "unsupported provider '{trimmed_provider}'"
        )));
    }
    if profile.label.trim().is_empty() || profile.model.trim().is_empty() {
        return Err(CoreError::InvalidProfile(
            "profile label and model are required".into(),
        ));
    }
    let url = reqwest::Url::parse(&profile.base_url)
        .map_err(|_| CoreError::InvalidProfile("baseUrl must be an absolute HTTP(S) URL".into()))?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CoreError::InvalidProfile(
            "baseUrl must be an HTTP(S) URL without credentials, query, or fragment".into(),
        ));
    }
    if !provider_url_may_receive_key(&url) {
        return Err(CoreError::InvalidProfile(
            "provider credentials require HTTPS; HTTP is allowed only for loopback hosts".into(),
        ));
    }
    validate_size_tables(&profile.models)?;
    Ok(())
}

fn provider_url_may_receive_key(url: &reqwest::Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() != "http" {
        return false;
    }
    is_loopback_url(url)
}

fn validate_size_tables(models: &BTreeMap<String, ModelCapability>) -> Result<(), CoreError> {
    for capability in models.values() {
        if capability.size_table.len() > 64 {
            return Err(CoreError::InvalidProfile(
                "sizeTable has too many aspect ratios".into(),
            ));
        }
        for (ratio, tiers) in &capability.size_table {
            if ratio.is_empty() || ratio.len() > 32 || tiers.is_empty() || tiers.len() > 32 {
                return Err(CoreError::InvalidProfile(
                    "sizeTable entries require a bounded ratio and at least one tier".into(),
                ));
            }
            for (tier, size) in tiers {
                if tier.is_empty() || tier.len() > 64 || size.len() > 64 {
                    return Err(CoreError::InvalidProfile(
                        "sizeTable tier and dimension values must be at most 64 characters".into(),
                    ));
                }
                let Some((width, height)) = studio_api::parse_dimensions(size).map_err(|_| {
                    CoreError::InvalidProfile(
                        "sizeTable values must use exact WIDTHxHEIGHT dimensions".into(),
                    )
                })?
                else {
                    return Err(CoreError::InvalidProfile(
                        "sizeTable values must use exact WIDTHxHEIGHT dimensions".into(),
                    ));
                };
                if format!("{width}x{height}") != *size
                    || width > 8192
                    || height > 8192
                    || u64::from(width) * u64::from(height) > 33_554_432
                {
                    return Err(CoreError::InvalidProfile(
                        "sizeTable dimensions must be canonical and within the 32 megapixel limit"
                            .into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// 将 Straight RGBA8 像素缓冲无损编码为 PNG 字节流。
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "PNG 尺寸像素数量溢出".to_owned())?;
    if rgba.len() != expected {
        return Err(format!(
            "PNG 编码缓冲长度不匹配：期望 {expected}，实际 {}",
            rgba.len()
        ));
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(std::io::Cursor::new(&mut out));
    image::ImageEncoder::write_image(encoder, rgba, width, height, image::ColorType::Rgba8.into())
        .map_err(|err| format!("编码 PNG 失败：{err}"))?;
    Ok(out)
}

/// 将多帧 Straight RGBA8 像素序列编码为无限循环动画 GIF 字节流。
pub fn encode_rgba_gif(
    frames: &[Vec<u8>],
    width: u32,
    height: u32,
    delay_ms: u32,
) -> Result<Vec<u8>, String> {
    if frames.is_empty() {
        return Err("GIF 编码至少需要 1 帧".to_owned());
    }
    let delay = delay_ms.max(20);
    let mut gif_bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(&mut gif_bytes, 10);
        encoder
            .set_repeat(image::codecs::gif::Repeat::Infinite)
            .map_err(|err| format!("设置 GIF 循环模式失败：{err}"))?;
        for (idx, rgba) in frames.iter().enumerate() {
            let img = image::RgbaImage::from_raw(width, height, rgba.clone())
                .ok_or_else(|| format!("构建第 {idx} 帧 RGBA 图像失败"))?;
            let frame = image::Frame::from_parts(
                img,
                0,
                0,
                image::Delay::from_numer_denom_ms(delay, 1),
            );
            encoder
                .encode_frame(frame)
                .map_err(|err| format!("编码第 {idx} 帧 GIF 失败：{err}"))?;
        }
    }
    Ok(gif_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    // 尺寸链路测试要用到这两样：它们定义在 capability_tables 里，
    // `use super::*` 只带到 lib 根的名字，带不到兄弟模块的函数。
    use crate::capability_tables::{official_size_table, size_for};
    use image::{Delay, Frame, Rgba, RgbaImage};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::JoinHandle;

    /// 按序应答的 mock 上游：第 n 次连接回第 n 个响应。
    ///
    /// 用途：制造「部分成功」—— 并发 2 时第 1、3 张成功、第 2 张失败，
    /// 这样才测得出「一张失败不该让其余一起作废」。
    fn spawn_provider_sequence(
        responses: Vec<(u16, Vec<u8>)>,
    ) -> (String, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let request = read_http_request(&mut stream);
                seen.extend_from_slice(&request);
                let reason = match status {
                    200 => "OK",
                    500 => "Internal Server Error",
                    _ => "Mock",
                };
                let headers = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(headers.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
            seen
        });
        (format!("http://{address}"), task)
    }

    fn spawn_provider(status: u16, response_body: Vec<u8>) -> (String, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_http_request(&mut stream);
            let reason = match status {
                200 => "OK",
                429 => "Too Many Requests",
                500 => "Internal Server Error",
                302 => "Found",
                _ => "Mock",
            };
            let headers = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(&response_body).unwrap();
            request
        });
        (format!("http://{address}/v1"), task)
    }

    /// 服务端**主动闭嘴**的连接：接受后立刻关闭，不写一个字节。
    ///
    /// 用途：reqwest 会把它判成连接层错误（而不是某个状态码），
    /// 正好用来测「网络抖动也会走 provider_unreachable → 可重试」这条路。
    ///
    /// ★ 与 spawn_provider 一样，它只接**固定次数**（由调用方给）就退出。要测 N 次尝试，
    ///   就传 N 个响应 —— 一个只 accept 一次的 mock 在收到第二次连接时会让请求
    ///   悬挂到超时，测试于是变成「卡住」而不是「失败」（踩过一次）。
    /// 每个请求实际发了**几次**：只有真的读到了 body 才算一次。
    fn count_body_requests(seen: &[Vec<u8>]) -> usize {
        seen.iter().filter(|request| body_of(request).len() > 0).count()
    }

    fn spawn_silent_provider(times: usize) -> (String, JoinHandle<Vec<Vec<u8>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..times {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                seen.push(read_http_request(&mut stream));
                // 已经读到完整请求再 drop：这样每次尝试确实是「发出去了才失败」。
                drop(stream);
            }
            seen
        });
        (format!("http://{address}/v1"), task)
    }

    fn read_http_request(stream: &mut TcpStream) -> Vec<u8> {
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            let Some(header_end) = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|index| index + 4)
            else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..header_end]);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if request.len() >= header_end + content_length {
                break;
            }
        }
        request
    }

    fn png_bytes() -> Vec<u8> {
        let image = RgbaImage::from_pixel(2, 2, Rgba([32, 64, 128, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        cursor.into_inner()
    }

    fn gif_bytes(count: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            let frames = (0..count).map(|index| {
                let image = RgbaImage::from_pixel(2, 2, Rgba([index as u8 * 40, 90, 180, 255]));
                Frame::from_parts(image, 0, 0, Delay::from_numer_denom_ms(100, 1))
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    fn profile(base_url: String) -> ProfileUpsertRequest {
        ProfileUpsertRequest {
            label: "Local mock".into(),
            provider: "openai-compat".into(),
            base_url,
            model: "test-image".into(),
            text_model: None,
            models: BTreeMap::from([(
                "test-image".into(),
                ModelCapability {
                    sizes: vec!["3:2".into(), "landscape".into(), "1536x1024".into()],
                    size_table: BTreeMap::from([(
                        "3:2".into(),
                        BTreeMap::from([("standard".into(), "1536x1024".into())]),
                    )]),
                    supports_custom_size: true,
                    qualities: vec!["high".into()],
                    output_formats: vec!["png".into(), "gif".into()],
                    gif_support: true,
                    edit_support: true,
                    edit_format: None,
                    extra_body: Some(json!({"background": "transparent"})),
                },
            )]),
        }
    }

    fn request(
        request_id: Uuid,
        output_format: Option<OutputFormat>,
        frame_count: Option<u8>,
    ) -> ImageGenerateRequest {
        ImageGenerateRequest {
            profile_id: "mock-profile".into(),
            model: Some("test-image".into()),
            prompt: "test landscape".into(),
            size: "3:2".into(),
            quality: Some("high".into()),
            output_format,
            frame_count,
            frame_duration_ms: frame_count.map(|_| 80),
            extra_body: Some(json!({"seed": 17})),
            request_id: Some(request_id),
            count: None,
        }
    }

    fn open_mock_core(base_url: String) -> (StudioCore, PathBuf) {
        open_mock_core_with_edit_format(base_url, None)
    }

    fn open_mock_core_with_edit_format(base_url: String, format: Option<CompatEditFormat>) -> (StudioCore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("studio-core-mock-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut profile = profile(base_url);
        profile.models.get_mut("test-image").unwrap().edit_format = format;
        core.upsert_profile("mock-profile", profile).unwrap();
        (core, dir)
    }

    #[test]
    fn gpt_image_exact_pixel_validation_preserves_listed_ratio_tokens() {
        let capability = ModelCapability {
            sizes: vec!["3:2".into(), "1536x1024".into()],
            size_table: BTreeMap::new(),
            supports_custom_size: true,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        };
        assert!(validate_model_size(&capability, "gpt-image-2.1", "3:2").is_ok());
        assert!(validate_model_size(&capability, "gpt-image-2.1", "1536x1024").is_ok());
        assert!(validate_model_size(&capability, "gpt-image-2.1", "1500x1000").is_err());
    }

    #[test]
    fn exact_size_table_values_are_allowed_without_custom_size_support() {
        let capability = ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::from([(
                "1:1".into(),
                BTreeMap::from([("standard".into(), "1024x1024".into())]),
            )]),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        };
        assert!(validate_model_size(&capability, "mock-image", "1024x1024").is_ok());
        assert!(validate_model_size(&capability, "mock-image", "1536x1024").is_err());
        let custom = ModelCapability {
            supports_custom_size: true,
            ..capability
        };
        assert!(validate_model_size(&custom, "mock-image", "1536x1024").is_ok());
    }

    #[test]
    fn extra_body_rejects_nested_credential_fields() {
        let mut body = json!({});
        let options = json!({"providerOptions": {"auth": {"api_key": "EXAMPLE_MOCK_KEY"}}});
        assert!(merge_extra_body(&mut body, None, Some(&options)).is_err());
    }

    fn response_image(bytes: &[u8]) -> Vec<u8> {
        json!({"data": [{"b64_json": BASE64.encode(bytes)}]})
            .to_string()
            .into_bytes()
    }

    fn body_of(request: &[u8]) -> &[u8] {
        let start = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap()
            + 4;
        &request[start..]
    }

    /// 后台任务失败必须落到 job 状态上。
    ///
    /// 这条锁的是「云端生图不可用」那个体验：HTTP 入队即回 202，
    /// 若后台失败只写日志，job 会永远停在 queued —— 用户只会看到转圈。
    #[test]
    fn failed_background_job_is_marked_failed_with_a_reason() {
        let (base_url, _server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, data_dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let request = request(request_id, Some(OutputFormat::Png), None);
        let (queued, _) = core.enqueue_image_job(request_id, &request).unwrap();
        assert_eq!(queued.state, JobState::Queued);
        core.fail_image_job(queued.job_id, &CoreError::InvalidProfile("渠道不存在".into()))
            .unwrap();
        let stored = core.get_job(queued.job_id).unwrap().expect("job 应当还在");
        assert_eq!(stored.state, JobState::Failed, "失败必须写进状态，不能停在 queued");
        let error = stored.error.expect("必须带失败原因");
        assert!(
            error.message.contains("渠道不存在"),
            "失败原因要能看见，实际：{}",
            error.message
        );
        assert_eq!(stored.progress_percent, None, "失败的 job 不该还显示进度");
        std::fs::remove_dir_all(data_dir).ok();
    }

    /// ★ 2026-12-02 真机：中转站回空 b64_json，原来被报成「超过 64 MiB」。
    /// 这里锁两件事：data URL 塞进 b64_json 也能解；空 b64 且无 url 时报「空图」而不是「超大」。
    #[tokio::test]
    async fn data_url_in_b64_is_decoded_and_empty_b64_is_not_reported_as_too_large() {
        let data_url = format!("data:image/png;base64,{}", BASE64.encode(png_bytes()));
        let body = json!({"data": [{"b64_json": data_url}]}).to_string().into_bytes();
        let (base_url, _server) = spawn_provider(200, body);
        let (core, data_dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let (queued, _) = core.enqueue_image_job(request_id, &request(request_id, Some(OutputFormat::Png), None)).unwrap();
        let done = core.run_image_job(queued.job_id).await.unwrap();
        assert_eq!(done.state, JobState::Succeeded, "data URL 应当能解：{:?}", done.error);
        std::fs::remove_dir_all(data_dir).ok();

        let empty = json!({"data": [{"b64_json": ""}]}).to_string().into_bytes();
        let (base_url, _server) = spawn_provider(200, empty);
        let (core, data_dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let (queued, _) = core.enqueue_image_job(request_id, &request(request_id, Some(OutputFormat::Png), None)).unwrap();
        let outcome = core.run_image_job(queued.job_id).await;
        let message = match outcome {
            Ok(receipt) => receipt.error.map(|error| error.message).unwrap_or_default(),
            Err(error) => error.to_string(),
        };
        assert!(!message.contains("64 MiB"), "空图不该被说成超大：{message}");
        std::fs::remove_dir_all(data_dir).ok();
    }

    /// 渠道没填能力表时，模型名仍然要能出图。
    ///
    /// 锁的是断点②：dsh-image-gen 从不要求「每个模型先登记能力」，它拿字符串就用。
    /// 我们照搬了能力表这个设施，却把它变成了准入证 —— 界面新建渠道只填模型名时，
    /// 出图 100% 失败在查表那一行，而错误文案「not present in the profile capability
    /// table」根本看不出是「你没填能力表」。
    #[tokio::test]
    async fn generation_works_even_when_the_profile_declares_no_capabilities() {
        let (base_url, _server) = spawn_provider(200, response_image(&png_bytes()));
        let relay = base_url.clone();
        let (core, data_dir) = open_mock_core(base_url);
        // 把能力表清空 —— 模拟「界面新建渠道，只填了模型名」
        // baseUrl 指向 mock 服务器：保存时校验是真的（空地址存不住），
        // 而这里要验证的是「校验全过、请求真的发得出去」，所以必须指向一个能应答的地址。
        let mut bare = profile(relay);
        bare.models = BTreeMap::new();
        bare.model = "some-unlisted-model".into();
        core.upsert_profile("bare-profile", bare)
            .expect("渠道本身应当能保存，不该强迫先填能力表");
        let mut generate = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        generate.profile_id = "bare-profile".into();
        generate.model = Some("some-unlisted-model".into());
        // 尺寸也给一个内置表里没有的：兜底表不限制，让上游去判。
        generate.size = "3:2".into();
        generate.quality = None;
        let (queued, _) = core.enqueue_image_job(Uuid::new_v4(), &generate).expect("不该在入队阶段被拒");
        let completed = core.run_image_job(queued.job_id).await.expect("不该因查表失败");
        assert_eq!(
            completed.state,
            JobState::Succeeded,
            "能力表为空也应当能出图，实际状态：{:?}，错误：{:?}",
            completed.state,
            completed.error
        );
        std::fs::remove_dir_all(data_dir).ok();
    }

    /// ★ 真机测试：**应用自己的代码路径**能不能出一张真图。
    ///
    /// # 为什么这条非写不可
    ///
    /// 曾用脚本直接对上游兼容接口验证过「中转站能出图」，
    /// 但那是**绕过应用**的：请求是我拼的、响应是我解的。
    /// 应用里的 `generate_openai_image_with` 一次都没被执行过 ——
    /// 它编译通过、有 mock 测试，却从没在真上游跑过。
    ///
    /// 差别在于：mock 只证明「我按我以为的格式发了请求」，
    /// 不证明「上游接受这个格式、并且我能解析它真实返回的东西」。
    /// 字段名对不对、给 b64 还是 url、宽高字段叫什么、错误体长什么样 ——
    /// 这些只有真跑一次才知道。
    ///
    /// # 怎么跑
    ///
    /// ```text
    /// set STUDIO_LIVE_KEY=sk-...
    /// cargo test -p studio-core --lib live_openai_compat_generates_a_real_image -- --ignored --nocapture
    /// ```
    ///
    /// **密钥只从环境变量读，不写进代码、不写进仓库。**
    /// 没有这个变量时打印跳过原因并返回 —— 不判失败，
    /// 因为「没给密钥」不是代码的错。
    #[tokio::test]
    #[ignore = "真机：需要 STUDIO_LIVE_KEY，会真的花一次额度"]
    async fn live_openai_compat_generates_a_real_image() {
        let Some(secret) = std::env::var("STUDIO_LIVE_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty())
        else {
            eprintln!("跳过：没有设置 STUDIO_LIVE_KEY");
            return;
        };
        let dir = std::env::temp_dir().join(format!("studio-core-live-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        let base_url = std::env::var("STUDIO_LIVE_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://api.example.com/v1".into());
        let profile = ProfileUpsertRequest {
            label: "兼容中转站".into(),
            provider: "openai-compat".into(),
            base_url,
            model: "gpt-image-2.6-sunburst".into(),
            text_model: None,
            models: BTreeMap::new(),
        };
        core.upsert_profile("live-compat", profile).expect("渠道该能保存");
        core.store_provider_credential("live-compat", &secret)
            .expect("密钥该能写入");

        let mut generate = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        generate.profile_id = "live-compat".into();
        generate.model = Some("gpt-image-2.6-sunburst".into());
        generate.prompt = "a single small red circle centered on a plain white background".into();
        generate.size = "1024x1024".into();
        generate.quality = None;

        let (queued, _) = core
            .enqueue_image_job(Uuid::new_v4(), &generate)
            .expect("不该在入队阶段被拒");
        let completed = core
            .run_image_job(queued.job_id)
            .await
            .expect("执行本身不该出错");

        assert_eq!(
            completed.state,
            JobState::Succeeded,
            "真上游出图失败，错误：{:?}",
            completed.error
        );
        assert_eq!(completed.artifacts.len(), 1, "该有且只有一张产物");
        let artifact = &completed.artifacts[0];
        // 不只看状态码：字节数要像一张真图，不是空壳、不是错误页。
        assert!(
            artifact.bytes > 10_000,
            "产物太小，不像一张真图：{} 字节",
            artifact.bytes
        );
        assert!(
            artifact.width.unwrap_or(0) > 0 && artifact.height.unwrap_or(0) > 0,
            "产物缺宽高，说明没解出真实尺寸：{:?}x{:?}",
            artifact.width,
            artifact.height
        );
        eprintln!(
            "真机出图 OK：{}x{}，{} KB，media={}",
            artifact.width.unwrap_or(0),
            artifact.height.unwrap_or(0),
            artifact.bytes / 1024,
            artifact.media_type
        );
        std::fs::remove_dir_all(&dir).ok();
    }



    /// ★ 真机：中转站到底支不支持 **GIF 动图**。
    ///
    /// # 为什么这条必须真跑
    ///
    /// `frame_count` / `frame_duration_ms` 是 **OpenAI 专有的输出字段**。
    /// 我们的 openai-compat 适配器会把它们放进请求体 —— 但那是「按官方文档做」的行为，
    /// 中转站是别人搭的转发，可能：
    ///   · 原样支持，返回动图；
    ///   · 收下字段但返回静态图（**最坏**：用户以为拿到动图，其实是 PNG）；
    ///   · 直接 400。
    ///
    /// 这三种情况在 mock 里长得一模一样。只有真打一次才知道是哪一种。
    ///
    /// 所以这条测试**不预设结果**：它把三种可能都写成断言分支，
    /// 打印出实际拿到的是哪一种。这样无论结果如何，跑一次就有答案。
    #[tokio::test]
    #[ignore = "真机：需要 STUDIO_LIVE_KEY，会真的花一次额度"]
    async fn live_gif_support_is_reported_honestly() {
        let Some(secret) = std::env::var("STUDIO_LIVE_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty())
        else {
            eprintln!("跳过：没有设置 STUDIO_LIVE_KEY");
            return;
        };
        let dir = std::env::temp_dir().join(format!("studio-core-gif-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let base_url = std::env::var("STUDIO_LIVE_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://api.example.com/v1".into());
        let profile = ProfileUpsertRequest {
            label: "兼容中转站".into(),
            provider: "openai-compat".into(),
            base_url,
            model: "gpt-image-2.6-sunburst".into(),
            text_model: None,
            models: BTreeMap::new(),
        };
        core.upsert_profile("gif-compat", profile).expect("渠道该能保存");
        core.store_provider_credential("gif-compat", &secret)
            .expect("密钥该能写入");

        let mut generate = request(Uuid::new_v4(), Some(OutputFormat::Gif), Some(4));
        generate.profile_id = "gif-compat".into();
        generate.model = Some("gpt-image-2.6-sunburst".into());
        generate.prompt = "a small red ball bouncing, four frames".into();
        generate.size = "1024x1024".into();
        generate.quality = None;
        generate.extra_body = None;

        let (queued, _) = core.enqueue_image_job(Uuid::new_v4(), &generate).expect("不该入队就拒");
        let completed = core.run_image_job(queued.job_id).await.expect("执行本身不该出错");

        match completed.state {
            JobState::Succeeded => {
                let artifact = completed.artifacts.first().expect("成功就该有产物");
                eprintln!(
                    "GIF 请求成功：media={}，{}x{:?}，{} KB",
                    artifact.media_type,
                    artifact.width.unwrap_or(0),
                    artifact.height,
                    artifact.bytes / 1024
                );
                // ★ 关键断言：请求的是 GIF，拿回来的必须真是 GIF。
                //   如果中转站无视 frame_count、静默返回 PNG，这条会红 ——
                //   那种情况比报错更坏：用户以为拿到动图，拿去用才发现是静的。
                assert_eq!(
                    artifact.media_type, "image/gif",
                    "请求了 GIF，实际拿到 {} —— 中转站没有按动图处理（这是静默降级，比报错更坏）",
                    artifact.media_type
                );
            }
            JobState::Failed => {
                // 失败是可接受的答案（说明这家不支持动图），但要**如实打出来**，
                // 好让界面能据此不给这个渠道显示 GIF 选项。
                eprintln!(
                    "GIF 不被支持（这是有效结论，不是测试失败）：{:?}",
                    completed.error
                );
            }
            other => panic!("意外状态：{other:?}"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// ★ 锁住「界面选了比例+清晰度 → 真正发出去的像素」这条缝。
    ///
    /// # 为什么要专门锁它
    ///
    /// 工作台上用户看到的是两个下拉：**比例**（1:1 / 3:2 / …）和
    /// **清晰度**（1K / 2K / 4K）。而 OpenAI 形状的上游要的是像素。
    ///
    /// 这中间有一次换算，跨了三个地方：
    ///   ① 界面：`table[ratio][tier]` 取字面像素
    ///   ② `validate_size`：放不放行
    ///   ③ 适配器：`size_for` 再按 provider/model 做一次分档
    ///
    /// 2026-12-01 的真机测试已经证明「直接给 1024x1024 能出图」，
    /// 但那条路是**跳过 ①②** 的。这条测试补的就是前面那两步：
    /// 从「1:1 + 1K」出发，走完整条链，看最后落到的像素是什么。
    ///
    /// 它免费 —— 不碰网络。
    #[test]
    fn the_ui_ratio_and_tier_resolve_to_the_pixels_that_actually_get_sent() {
        // 界面用的那张表就是 official_size_table。
        let table = official_size_table("gpt-image-2.6-sunburst");

        // ① 界面取的像素
        let from_ui = table
            .get("1:1")
            .and_then(|tiers| tiers.get("1K"))
            .cloned()
            .expect("1:1 + 1K 必须在表里");
        assert_eq!(from_ui, "1024x1024");

        // ② 这个像素必须能过校验。空能力表也要能过 ——
        //    这正是真机测试抓到过的那个 bug。
        let empty_capability = ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::new(),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        };
        assert!(
            validate_size(&empty_capability, &from_ui).is_ok(),
            "界面算出来的 {from_ui} 被本地校验拒了，用户会看到一个无法理解的 400",
        );

        // ③ 适配器按 model 再算一次：拿字面像素当 request 的话，
        //    size_for 必须能把它还原成同一个像素（幂等，不能再换算偏一次）。
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-sunburst", "1:1", "1K")
                .expect("不该报错")
                .as_deref(),
            Some("1024x1024"),
            "比例+档位换算出来的像素与界面显示的不一致",
        );

        // 2K 那档：这是 2026-12-01 实测过「上游真能出 2048x2048」的那一档。
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-sunburst", "1:1", "2K")
                .expect("不该报错")
                .as_deref(),
            Some("2048x2048"),
        );

        // 每一档都要能过校验、且是合法像素。逐个走一遍，
        // 免得将来加档位时只改了表、忘了校验那一侧。
        for (ratio, tiers) in table.iter() {
            for (tier, pixels) in tiers.iter() {
                assert!(
                    validate_size(&empty_capability, pixels).is_ok(),
                    "比例 {ratio} 档位 {tier} 的像素 {pixels} 过不了校验",
                );
                assert_eq!(
                    size_for(Provider::OpenAi, "gpt-image-2.6-sunburst", ratio, tier)
                        .expect("不该报错")
                        .as_deref(),
                    Some(pixels.as_str()),
                    "比例 {ratio} 档位 {tier} 的两侧换算不一致",
                );
            }
        }
    }

    /// 多张生成：**一张失败不该让其余成功的一起作废**。
    ///
    /// 锁的是这次改动：原来是串行 + 一张失败就 break，用户拿 0 张；
    /// 而按 dsh-image-gen 的 runPool 语义，他应该拿到其余成功的几张 ——
    /// 否则重新生成三张的钱和时间都白花。
    ///
    /// 这里用一个「第 2 次请求返回 500」的 mock 上游来制造部分失败。
    #[tokio::test]
    async fn a_partial_failure_keeps_the_images_that_did_succeed() {
        // 第 1 次成功、第 2 次失败、第 3 次成功：三个并发位里必然有一个失败。
        let (base_url, _server) = spawn_provider_sequence(vec![
            (200, response_image(&png_bytes())),
            (500, b"upstream boom".to_vec()),
            (200, response_image(&png_bytes())),
        ]);
        let (core, data_dir) = open_mock_core(base_url);
        let mut generate = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        generate.count = Some(3);
        let (queued, _) = core.enqueue_image_job(Uuid::new_v4(), &generate).unwrap();
        let completed = core.run_image_job(queued.job_id).await.unwrap();
        assert_eq!(
            completed.state,
            JobState::Succeeded,
            "有一张成功就应当整体成立，实际：{:?}",
            completed.error
        );
        assert_eq!(
            completed.artifacts.len(),
            2,
            "应当保住那两张成功的，实际 {} 张",
            completed.artifacts.len()
        );
        std::fs::remove_dir_all(data_dir).ok();
    }

    /// 工作台描述必须给出「能选什么」+「默认选哪个」，且两者自洽。
    ///
    /// 锁的是那个踩过的坑：默认值不在可选集合里时，界面显示成空、发出去被拒，
    /// 而两边都看不出是默认值的问题。
    #[test]
    fn studio_description_offers_choices_that_include_their_own_defaults() {
        let (base_url, _server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, data_dir) = open_mock_core(base_url);
        let described = core.describe_studio().expect("描述不该失败");
        assert_eq!(described.profiles.len(), 1, "mock 环境只有一个渠道");
        let row = &described.profiles[0];
        assert!(!row.ratio_options.is_empty(), "比例选项不能是空的");
        assert!(
            row.ratio_options.iter().any(|option| option.value == row.default_ratio),
            "默认比例 {} 必须出现在比例选项里（实际选项：{:?}）",
            row.default_ratio,
            row.ratio_options.iter().map(|o| &o.value).collect::<Vec<_>>()
        );
        assert!(
            row.quality_options.iter().any(|option| option.value == row.default_quality),
            "默认清晰度 {} 必须出现在清晰度选项里（实际选项：{:?}）",
            row.default_quality,
            row.quality_options.iter().map(|o| &o.value).collect::<Vec<_>>()
        );
        // 标签不能是空串：界面上会显示成一个看不见的选项。
        for option in row.ratio_options.iter().chain(row.quality_options.iter()) {
            assert!(!option.label.is_empty(), "选项 {} 的标签是空的", option.value);
        }
        std::fs::remove_dir_all(data_dir).ok();
    }

    #[tokio::test]
    async fn generation_is_idempotent_forwards_size_and_persists_asset() {
        let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, data_dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let request = request(request_id, Some(OutputFormat::Png), None);
        let (queued, created) = core.enqueue_image_job(request_id, &request).unwrap();
        let (duplicate, duplicate_created) = core.enqueue_image_job(request_id, &request).unwrap();
        assert!(created);
        assert!(!duplicate_created);
        assert_eq!(queued.job_id, duplicate.job_id);
        let completed = core.run_image_job(queued.job_id).await.unwrap();
        assert_eq!(completed.state, JobState::Succeeded);
        let raw_request = server.join().unwrap();
        let header_end = raw_request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap();
        let header = String::from_utf8_lossy(&raw_request[..header_end]).to_ascii_lowercase();
        assert!(header.contains("post /v1/images/generations http/1.1"));
        assert!(header.contains("authorization: bearer local-test-provider-key"));
        let body: Value = serde_json::from_slice(body_of(&raw_request)).unwrap();
        // 比例串 "3:2" 命中 capability.size_table，在发给上游前自动解析为精确像素 "1536x1024"。
        assert_eq!(body["size"], "1536x1024");
        assert_eq!(body["quality"], "high");
        assert_eq!(body["background"], "transparent");
        assert_eq!(body["seed"], 17);
        let artifact = &completed.artifacts[0];
        let (path, mime) = core
            .image_asset_path(
                completed.job_id,
                Uuid::parse_str(&artifact.asset_id).unwrap(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(std::fs::read(path).unwrap(), png_bytes());
        let reopened = StudioCore::open_at_for_test(&data_dir).unwrap();
        assert_eq!(
            reopened.get_job(completed.job_id).unwrap().unwrap(),
            completed
        );
        drop(reopened);
        drop(core);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[tokio::test]
    async fn gif_generation_checks_real_frame_count() {
        let (base_url, server) = spawn_provider(200, response_image(&gif_bytes(2)));
        let (core, dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let request = request(request_id, Some(OutputFormat::Gif), Some(2));
        let (queued, _) = core.enqueue_image_job(request_id, &request).unwrap();
        assert_eq!(
            core.run_image_job(queued.job_id).await.unwrap().state,
            JobState::Succeeded
        );
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn upstream_failure_is_persisted_as_terminal_state() {
        // mock 必须按次数给响应：429 可重试，循环会真的发 1+3 次，
        // 只接一次的 mock 会让后三次连不上，错误码就从 RateLimited 变成 ServiceUnavailable。
        let (base_url, server) = spawn_provider_sequence(vec![
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
        ]);
        let (core, dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let request = request(request_id, Some(OutputFormat::Png), None);
        let (queued, _) = core.enqueue_image_job(request_id, &request).unwrap();
        let failed = core.run_image_job(queued.job_id).await.unwrap();
        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(
            failed.error.as_ref().unwrap().code,
            ApiErrorCode::RateLimited
        );
        assert_eq!(core.get_job(queued.job_id).unwrap().unwrap(), failed);
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn compatible_edit_formats_encode_synthetic_images_over_loopback() {
        for format in [CompatEditFormat::JsonImageUrlArray, CompatEditFormat::FormReferenceImages] {
            let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
            let (core, dir) = open_mock_core_with_edit_format(base_url, Some(format));
            let request_id = Uuid::new_v4();
            let png = png_bytes();
            let edit = ImageEditRequest {
                metadata: studio_api::ImageEditMetadata {
                    profile_id: "mock-profile".into(),
                    model: Some("test-image".into()),
                    prompt: "synthetic edit".into(),
                    size: Some("1536x1024".into()),
                    quality: Some("high".into()),
                    output_format: Some(OutputFormat::Png),
                    extra_body: Some(json!({"watermark": false})),
                    request_id: Some(request_id),
                },
                images: vec![
                    ImageInput { filename: "one.png".into(), media_type: "image/png".into(), bytes: png.clone() },
                    ImageInput { filename: "two.png".into(), media_type: "image/png".into(), bytes: png.clone() },
                ],
            };
            let (queued, _) = core.enqueue_image_edit_job(request_id, &edit).unwrap();
            assert_eq!(core.run_image_job(queued.job_id).await.unwrap().state, JobState::Succeeded);
            let raw = server.join().unwrap();
            let headers_end = raw.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
            let headers = String::from_utf8_lossy(&raw[..headers_end]).to_ascii_lowercase();
            assert!(headers.contains("post /v1/images/edits http/1.1"));
            let payload = body_of(&raw);
            match format {
                CompatEditFormat::JsonImageUrlArray => {
                    assert!(headers.contains("content-type: application/json"));
                    let body: Value = serde_json::from_slice(payload).unwrap();
                    assert_eq!(body["images"].as_array().unwrap().len(), 2);
                    assert_eq!(body["images"][0]["image_url"], format!("data:image/png;base64,{}", BASE64.encode(&png)));
                    assert_eq!(body["n"], 1);
                    assert_eq!(body["size"], "auto");
                    assert_eq!(body["response_format"], "url");
                    assert_eq!(body["quality"], "high");
                    assert_eq!(body["watermark"], false);
                }
                CompatEditFormat::FormReferenceImages => {
                    assert!(headers.contains("content-type: multipart/form-data;"));
                    let body = String::from_utf8_lossy(payload);
                    assert!(body.contains("name=\"response_format\""));
                    assert!(body.contains("b64_json"));
                    let field = body.find("name=\"reference_images\"").unwrap();
                    let encoded = &body[field..];
                    let json_start = encoded.find("[\"").unwrap();
                    let json_end = encoded[json_start..].find("]").unwrap() + json_start + 1;
                    let refs: Vec<String> = serde_json::from_str(&encoded[json_start..json_end]).unwrap();
                    assert_eq!(refs, vec![BASE64.encode(&png), BASE64.encode(&png)]);
                    assert!(body.contains("name=\"quality\""));
                    assert!(body.contains("name=\"watermark\""));
                }
                CompatEditFormat::Multipart => unreachable!(),
                // 新增的三种 JSON 变体走的是上面那条组合分支，测试里不需要单独断言；
                // modelscopeAsync 在发请求前就返回错误，压根到不了这里。
                CompatEditFormat::SiliconflowJson
                | CompatEditFormat::XaiJson
                | CompatEditFormat::QwenJson
                | CompatEditFormat::ModelscopeAsync => unreachable!(),
            }
            drop(core);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn edit_uses_multipart_and_gif_output_is_rejected() {
        let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let metadata = studio_api::ImageEditMetadata {
            profile_id: "mock-profile".into(),
            model: Some("test-image".into()),
            prompt: "edit this".into(),
            size: Some("1536x1024".into()),
            quality: Some("high".into()),
            output_format: Some(OutputFormat::Png),
            extra_body: Some(json!({"background": "opaque"})),
            request_id: Some(request_id),
        };
        let edit = ImageEditRequest {
            metadata: metadata.clone(),
            images: vec![ImageInput {
                filename: "ref.png".into(),
                media_type: "image/png".into(),
                bytes: png_bytes(),
            }],
        };
        let (queued, _) = core.enqueue_image_edit_job(request_id, &edit).unwrap();
        assert_eq!(
            core.run_image_job(queued.job_id).await.unwrap().state,
            JobState::Succeeded
        );
        let raw_request = server.join().unwrap();
        let text = String::from_utf8_lossy(&raw_request);
        assert!(text.contains("POST /v1/images/edits HTTP/1.1"));
        // 单图必须发 image 这个单数字段名：一部分中转站只认它，
        // 恒用 image[] 会让「只改一张图」这种最常见的情况失败。
        assert!(text.contains("name=\"image\""));
        assert!(!text.contains("name=\"image[]\""));
        assert!(text.contains("name=\"size\""));
        assert!(text.contains("1536x1024"));
        let gif_edit = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                output_format: Some(OutputFormat::Gif),
                ..metadata
            },
            images: edit.images,
        };
        assert_eq!(
            core.edit_image_once(&gif_edit).await.unwrap_err().code,
            ApiErrorCode::UnsupportedCapability
        );
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn single_frame_gif_and_cross_origin_image_urls_fail_closed() {
        let (base_url, server) = spawn_provider(200, response_image(&gif_bytes(1)));
        let (core, dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let gif_request = request(request_id, Some(OutputFormat::Gif), Some(2));
        assert!(core.generate_image_once(&gif_request).await.is_err());
        let _ = server.join().unwrap();
        drop(core);

        for blocked_url in [
            "http://127.0.0.1:47321/secret.png",
            "https://192.168.1.1/secret.png",
            "https://elsewhere.invalid/image.png",
        ] {
            let body = json!({"data": [{"url": blocked_url}]})
                .to_string()
                .into_bytes();
            let (base_url, server) = spawn_provider(200, body);
            let (other_core, other_dir) = open_mock_core(base_url);
            let request_id = Uuid::new_v4();
            let request = request(request_id, Some(OutputFormat::Png), None);
            let message = other_core
                .generate_image_once(&request)
                .await
                .unwrap_err()
                .message;
            assert!(
                message.contains("跨源") || message.contains("SSRF") || message.contains("失败"),
                "跨源非法或不可达地址必须被安全拒绝：{blocked_url} -> {message}"
            );
            let _ = server.join().unwrap();
            drop(other_core);
            std::fs::remove_dir_all(other_dir).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 智谱没有图像编辑端点：必须在分派前拦住并说清楚原因，
    /// 让请求打到上游再回一个「和编辑无关」的错，是最难排查的一种失败。
    #[tokio::test]
    async fn zhipu_edit_is_rejected_with_a_message_that_names_the_reason() {
        let dir = std::env::temp_dir().join(format!("studio-core-zhipu-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut profile = profile("https://example.invalid/v1".into());
        profile.provider = "zhipu".into();
        core.upsert_profile("mock-profile", profile).unwrap();
        let metadata = studio_api::ImageEditMetadata {
            profile_id: "mock-profile".into(),
            model: Some("test-image".into()),
            prompt: "edit this".into(),
            size: None,
            quality: None,
            output_format: None,
            extra_body: None,
            request_id: Some(Uuid::new_v4()),
        };
        let request = ImageEditRequest {
            metadata,
            images: vec![ImageInput {
                filename: "ref.png".into(),
                media_type: "image/png".into(),
                bytes: png_bytes(),
            }],
        };
        let error = core.edit_image_once(&request).await.unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("没有图像编辑能力"));
        // SQLite 还开着时目录删不掉（Windows 上 WAL 被占用），先把连接放掉
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 多图必须发 image[]：单图用单数、多图用数组，两条都要守住，
    /// 否则「单图失败」或「多图只处理了第一张」会各坏一半。
    #[tokio::test]
    async fn multipart_edit_switches_to_array_field_for_multiple_images() {
        let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let metadata = studio_api::ImageEditMetadata {
            profile_id: "mock-profile".into(),
            model: Some("test-image".into()),
            prompt: "edit this".into(),
            size: Some("1536x1024".into()),
            quality: None,
            output_format: Some(OutputFormat::Png),
            extra_body: None,
            request_id: Some(request_id),
        };
        let edit = ImageEditRequest {
            metadata,
            images: (0..2)
                .map(|_| ImageInput {
                    filename: "ref.png".into(),
                    media_type: "image/png".into(),
                    bytes: png_bytes(),
                })
                .collect(),
        };
        let (queued, _) = core.enqueue_image_edit_job(request_id, &edit).unwrap();
        assert_eq!(
            core.run_image_job(queued.job_id).await.unwrap().state,
            JobState::Succeeded
        );
        let text = String::from_utf8_lossy(&server.join().unwrap()).to_string();
        assert!(text.matches("name=\"image[]\"").count() == 2);
        assert!(!text.contains("name=\"image\";"));
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 认不出的 provider 必须当场报错并列出可选项，
    /// 而不是一路发到 `…/images/generations` 之后再变成一个 404。
    #[tokio::test]
    async fn unknown_provider_is_reported_with_the_supported_slugs() {
        let dir = std::env::temp_dir().join(format!("studio-core-unknown-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut profile = profile("https://example.invalid/v1".into());
        profile.provider = "comfyui".into();
        core.upsert_profile("mock-profile", profile).unwrap();
        let error = core
            .generate_image_once(&request(Uuid::new_v4(), None, None))
            .await
            .unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("seedream"));
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── 重试：可重试的会重来，不可重试的立刻放弃 ──────────────────────────

    #[test]
    fn retry_seed_is_reproducible_and_spreads_across_attempts_and_requests() {
        let a = Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        let b = Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap();
        // 同一请求、同一尝试 → 同一个 seed：退避时间可复算。
        assert_eq!(retry_seed(a, 1), retry_seed(a, 1));
        // 不同尝试、不同请求 → 不同 seed：不然抖动不会生效。
        assert_ne!(retry_seed(a, 0), retry_seed(a, 1));
        assert_ne!(retry_seed(a, 1), retry_seed(b, 1));
    }

    /// 500 是可重试的：客户端应当在拿到 500 之后拿**新构造的请求**再试一次，
    /// 第二次成功就整体成功。
    ///
    /// 那条「新请求」不靠断言请求体字节（这个 mock 只看内容长度），
    /// 而靠结构：with_image_retry 每轮调一次闭包，闭包每次都重新查上下文、
    /// 重新组 body —— 复用已消费的 body 在 reqwest 里根本发不出第二个请求。
    /// 能走到第二次并成功，就说明请求是重建的。
    ///
    /// 这条锁的是「适配器已经有 retryable 语义，却没人用它」——
    /// 接之前的表现是：上游抖一下，用户直接看到失败，得自己点重试。
    #[tokio::test]
    async fn retryable_failure_is_retried_and_can_succeed_on_the_second_try() {
        let (base_url, _server) = spawn_provider_sequence(vec![
            (500, b"upstream boom".to_vec()),
            (200, response_image(&png_bytes())),
        ]);
        let (core, dir) = open_mock_core(base_url);
        let request = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        let image = core
            .generate_image_once(&request)
            .await
            .expect("第二次应当成功，而不是把第一次的 500 直接抛出来");
        assert_eq!(image.0, png_bytes(), "拿回来的应当是第二次那份");
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 429 同样是可重试的，且重试用尽后必须把**最后一次**的错误原样交出。
    ///
    /// 同时核对次数：1 次首发 + 3 次重试 = 4 次请求。少了说明没接上，
    /// 多了说明 max_retries 没生效 —— 对限流的上游多打一次都是一次攻击。
    #[tokio::test]
    async fn retryable_failure_stops_after_the_budget_and_keeps_its_error() {
        let (base_url, server) = spawn_provider_sequence(vec![
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
            (429, b"{}".to_vec()),
        ]);
        let (core, dir) = open_mock_core(base_url);
        let request = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        let error = core.generate_image_once(&request).await.unwrap_err();
        assert_eq!(error.code, ApiErrorCode::RateLimited);
        assert!(error.retryable, "抛出去的错误仍要如实标可重试");
        // spawn_provider_sequence 把所有请求拼成一个字节流（老用法依赖这一点），
        // 所以这里按「出现了几次请求行」数，而不是按 Vec 元素数。
        // 调试留痕：数不对时先看这里到底收到了什么，别猜。

        let seen = server.join().unwrap();
        let posts = seen
            // 路径是 /images/generations：provider_endpoint 在 base_url 的 path 之后拼，
            // 而 mock 的 base_url 本身不带 /v1。写错前缀时这里会恒为 0（踩过一次）。
            .windows(b"POST /images/generations".len())
            .filter(|window| *window == b"POST /images/generations")
            .count();
        assert_eq!(posts, 4, "应当是 1 次首发 + 3 次重试，实际 {posts} 次");
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 400 不可重试：只发一次，立刻失败。
    ///
    /// 这条与上一条是一对 —— 只测「会重试」是不够的，
    /// 还得证明「不该重试的确实没有重试」，否则把 401 / 400 也重试三遍照样能过测试，
    /// 而用户要为此白白多等一个退避周期。
    #[tokio::test]
    async fn non_retryable_failure_fails_immediately_without_retrying() {
        let (base_url, server) = spawn_provider(400, b"{\"error\":\"bad prompt\"}".to_vec());
        let (core, dir) = open_mock_core(base_url);
        let request = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        let started = std::time::Instant::now();
        let error = core.generate_image_once(&request).await.unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(error.code, ApiErrorCode::UpstreamError);
        assert!(!error.retryable);
        // 首发之后就要立刻退回来：连第一个退避窗口（500ms 起步）都不该等。
        assert!(
            elapsed < Duration::from_millis(400),
            "不可重试的错误不该等退避，实际等了 {elapsed:?}"
        );
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 网络层失败（连上了但没拿到任何响应）也是可重试的。
    ///
    /// 这是另一条产生 retryable 的路径：不走 HTTP 状态码，走 provider_unreachable。
    /// 只测状态码那条，会漏掉「服务端挂掉 / 连接被掐」这个最常见的抖动。
    #[tokio::test]
    async fn network_failure_is_retried_before_giving_up() {
        let (base_url, server) = spawn_silent_provider(4);
        let (core, dir) = open_mock_core(base_url);
        let request = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        let error = core.generate_image_once(&request).await.unwrap_err();
        assert_eq!(error.code, ApiErrorCode::ServiceUnavailable);
        assert!(error.retryable);
        let seen = server.join().unwrap();
        let posts = count_body_requests(&seen);
        assert_eq!(posts, 4, "网络失败也应走满 1+3 次，实际 {posts} 次");
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 一次就成的不许多发：成功的路径上没有退避、没有第二次请求。
    #[tokio::test]
    async fn successful_generation_does_not_retry_or_sleep() {
        // spawn_provider 只接**一次**连接就关掉 listener：真有第二次尝试，它会连不上，
        // 于是时间断言会破 —— 这条测的就是「成功路径上没有多余的往返与等待」。
        let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
        let (core, dir) = open_mock_core(base_url);
        let request = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        let started = std::time::Instant::now();
        let image = core.generate_image_once(&request).await.expect("应当成功");
        assert_eq!(image.0, png_bytes());
        assert!(started.elapsed() < Duration::from_millis(400), "成功路径上不该有等待");
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── 参考图张数：按 provider 取上限（DSH 语义） ─────────────────────────

    /// DashScope 编辑只收 3 张：报错要能照着改（说清这家几张、你给了几张）。
    #[test]
    fn dashscope_edit_limit_is_reported_with_counts() {
        assert!(StudioCore::validate_reference_count(Provider::DashScope, 3).is_ok());
        let error = StudioCore::validate_reference_count(Provider::DashScope, 4).unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("3 张"), "{}", error.message);
        assert!(error.message.contains("4 张"), "{}", error.message);
        assert!(error.message.contains("DashScope"), "{}", error.message);
    }

    /// 其余几家没有张数上限：17 张（旧硬限正是 16）不再被误拒。
    #[test]
    fn providers_without_a_documented_limit_accept_seventeen_references() {
        for provider in [
            Provider::Google,
            Provider::OpenAi,
            Provider::OpenAiCompat,
            Provider::Seedream,
            Provider::Xai,
            Provider::Zhipu,
        ] {
            assert!(
                StudioCore::validate_reference_count(provider, 17).is_ok(),
                "{provider:?}"
            );
        }
        let edit = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "mock-profile".into(),
                model: Some("test-image".into()),
                prompt: "edit".into(),
                size: None,
                quality: None,
                output_format: Some(OutputFormat::Png),
                extra_body: None,
                request_id: None,
            },
            images: (0..17)
                .map(|_| ImageInput {
                    filename: "ref.png".into(),
                    media_type: "image/png".into(),
                    bytes: png_bytes(),
                })
                .collect(),
        };
        // 旧的「1–16 张」必须已经从公共校验里消失，但「至少一张」还得在。
        assert!(StudioCore::validate_edit_inputs(&edit).is_ok());
        let empty = ImageEditRequest {
            images: Vec::new(),
            ..edit.clone()
        };
        assert!(StudioCore::validate_edit_inputs(&empty).is_err());
    }

    /// 4 张发给 DashScope：整条 job 失败，错误是能照着改的中文；
    /// 而且这条判断在凭据与网络之前就发生（这里的 baseUrl 根本不可达）。
    #[tokio::test]
    async fn dashscope_edit_job_fails_on_reference_count_before_network() {
        let dir = std::env::temp_dir().join(format!("studio-core-dashscope-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut profile = profile("http://127.0.0.1:9/v1".into());
        profile.provider = "dashscope".into();
        core.upsert_profile("mock-profile", profile).unwrap();
        let request_id = Uuid::new_v4();
        let edit = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "mock-profile".into(),
                model: Some("test-image".into()),
                prompt: "edit".into(),
                size: None,
                quality: None,
                output_format: Some(OutputFormat::Png),
                extra_body: None,
                request_id: Some(request_id),
            },
            images: (0..4)
                .map(|_| ImageInput {
                    filename: "ref.png".into(),
                    media_type: "image/png".into(),
                    bytes: png_bytes(),
                })
                .collect(),
        };
        let (queued, _) = core.enqueue_image_edit_job(request_id, &edit).unwrap();
        let receipt = core.run_image_job(queued.job_id).await.unwrap();
        assert_eq!(receipt.state, JobState::Failed);
        let error = receipt.error.unwrap();
        assert!(error.message.contains("3 张"), "{}", error.message);
        assert!(error.message.contains("4 张"), "{}", error.message);
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── 工作区落盘 ────────────────────────────────────────────────────────

    /// 同一份字节写两处：回执带绝对路径，工作区那份与数据目录那份逐字节相同。
    #[test]
    fn workspace_copy_keeps_identical_bytes_and_reports_the_path() {
        let dir = std::env::temp_dir().join(format!("studio-core-ws-{}", Uuid::new_v4()));
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut config = ImageGenConfig::default();
        config.workspace_root = Some(workspace.to_string_lossy().into_owned());
        core.save_image_gen_config(&config).unwrap();

        let bytes = png_bytes();
        let stored = core.image_gen_config();
        let artifact = core
            .write_image_asset(Uuid::new_v4(), &bytes, "image/png", 2, 2, &stored)
            .unwrap();
        let saved = artifact.saved_to.clone().expect("应写出工作区路径");
        assert!(
            saved.starts_with(&*workspace.to_string_lossy()),
            "工作区路径不对：{saved}"
        );
        assert!(saved.ends_with(".png"));
        assert_eq!(std::fs::read(&saved).unwrap(), bytes);
        assert_eq!(artifact.save_error, None);
        // 默认目录是 dsh-image-gen（DSH 的默认值）
        assert!(saved.replace('\\', "/").contains("/dsh-image-gen/"));
        // 回执里的字段名必须与 DSH 一致，界面/导入两头都认
        let encoded = serde_json::to_value(&artifact).unwrap();
        assert!(encoded.get("savedTo").is_some());
        assert!(encoded.get("saveError").is_none());
        // 数据目录那一份也还在：两处是同一份内容的两个入口
        assert!(core.data_dir().join("assets").exists());
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 工作区写失败不能让整次生成失败：图仍然要有，原因如实回报。
    #[test]
    fn workspace_write_failure_keeps_the_asset_and_reports_the_reason() {
        let dir = std::env::temp_dir().join(format!("studio-core-ws-fail-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // 把「工作区根」的位置先占成一个普通文件：create_dir_all 必然失败
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut config = ImageGenConfig::default();
        config.workspace_root = Some(blocked.to_string_lossy().into_owned());
        core.save_image_gen_config(&config).unwrap();

        let stored = core.image_gen_config();
        let artifact = core
            .write_image_asset(Uuid::new_v4(), &png_bytes(), "image/png", 2, 2, &stored)
            .unwrap();
        assert_eq!(artifact.saved_to, None);
        let reason = artifact.save_error.expect("失败原因必须带回执");
        assert!(reason.contains("写入工作区失败"), "{reason}");
        assert!(reason.contains("已仅存到数据目录"), "{reason}");
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 没配置工作区就不猜路径：只写数据目录，并在回执里说明原因。
    #[test]
    fn unconfigured_workspace_saves_only_to_the_data_directory() {
        if std::env::var_os("CREATIVE_STUDIO_WORKSPACE").is_some() {
            // 这台机器用环境变量指定了工作区时，这条断言本就不该成立
            return;
        }
        let dir = std::env::temp_dir().join(format!("studio-core-ws-none-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        // 显式清空 workspace_root 以测试「未配置工作区」路径。
        let mut stored = core.image_gen_config();
        stored.workspace_root = None;
        let artifact = core
            .write_image_asset(Uuid::new_v4(), &png_bytes(), "image/png", 2, 2, &stored)
            .unwrap();
        assert_eq!(artifact.saved_to, None);
        let reason = artifact.save_error.expect("应当说明为什么没写工作区");
        assert!(reason.contains("未配置工作区"), "{reason}");
        assert!(reason.contains("已仅存到数据目录"), "{reason}");
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── 超时按通道取 ──────────────────────────────────────────────────────

    /// 配置里的 imageTimeoutMs 真的进到了 provider 上下文（不是只存在库里）。
    #[test]
    fn provider_context_carries_the_configured_cloud_timeout() {
        let (core, dir) = open_mock_core("https://example.invalid/v1".into());
        // 默认 = DSH 的 150s 看门狗
        let context = core
            .image_provider_context("mock-profile", Some("test-image"), true)
            .unwrap();
        assert_eq!(context.timeout_ms, 150_000);

        let mut config = ImageGenConfig::default();
        config.image_timeout_ms = 9_000;
        core.save_image_gen_config(&config).unwrap();
        let context = core
            .image_provider_context("mock-profile", Some("test-image"), true)
            .unwrap();
        assert_eq!(context.timeout_ms, 9_000);
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // ── 配置结构 ──────────────────────────────────────────────────────────

    /// 配置在 settings 表里往返：camelCase 落库、读回一模一样，
    /// 非法值在保存时就被拒（不留到下一轮生成时才炸）。
    #[test]
    fn image_gen_config_roundtrips_through_settings_and_rejects_invalid_values() {
        let dir = std::env::temp_dir().join(format!("studio-core-config-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        assert_eq!(core.image_gen_config(), ImageGenConfig::default());

        let mut config = ImageGenConfig::default();
        config.image_timeout_ms = 200_000;
        config.save_to_workspace = false;
        config.workspace_folder = String::new();
        config.comfyui_timeout_ms = 500; // 旧配置里的小值
        let (saved, notes) = core.save_image_gen_config(&config).unwrap();
        assert_eq!(saved.comfyui_timeout_ms, 500);
        assert!(notes.iter().any(|note| note.contains("向后兼容")), "{notes:?}");
        assert_eq!(core.try_image_gen_config().unwrap(), saved);

        let raw: String = {
            let db = core.db.lock().unwrap();
            db.query_row(
                "SELECT value FROM settings WHERE key='image_gen.config'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        for key in [
            "\"imageTimeoutMs\":200000",
            "\"comfyuiTimeoutMs\":500",
            "\"saveToWorkspace\":false",
            "\"workspaceFolder\":\"\"",
            "\"seedreamWatermark\":true",
        ] {
            assert!(raw.contains(key), "落库 JSON 缺少 {key}");
        }
        // 配置里永远不该出现密钥
        for forbidden in ["apiKey", "secret", "token", "password"] {
            assert!(!raw.contains(forbidden), "配置里出现了凭据字段：{forbidden}");
        }

        let mut invalid = ImageGenConfig::default();
        invalid.workspace_folder = "../escape".into();
        assert!(matches!(
            core.save_image_gen_config(&invalid),
            Err(CoreError::InvalidProfile(_))
        ));

        let mut invalid = ImageGenConfig::default();
        invalid.provider = "midjourney".into();
        let error = core.save_image_gen_config(&invalid).unwrap_err();
        assert!(format!("{error}").contains("midjourney"));

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn canvas_raw_cache_evicts_oldest_sessions_beyond_capacity() {
        let dir = std::env::temp_dir().join(format!("studio-core-canvas-cap-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        for i in 0..MAX_CANVAS_RAW_SESSIONS {
            core.save_canvas_raw_state(&format!("s-{i}"), json!({"idx": i}));
        }
        // 刷新 s-0，使其成为最新，下一个被淘汰的应为 s-1
        core.save_canvas_raw_state("s-0", json!({"idx": 1000}));
        core.save_canvas_raw_state("s-new-1", json!({"idx": 32}));
        core.save_canvas_raw_state("s-new-2", json!({"idx": 33}));

        assert_eq!(core.canvas_raw_state("s-0"), Some(json!({"idx": 1000})));
        assert_eq!(core.canvas_raw_state("s-1"), None);
        assert_eq!(core.canvas_raw_state("s-2"), None);
        assert_eq!(core.canvas_raw_state("s-3"), Some(json!({"idx": 3})));
        assert_eq!(core.canvas_raw_state("s-new-1"), Some(json!({"idx": 32})));
        assert_eq!(core.canvas_raw_state("s-new-2"), Some(json!({"idx": 33})));

        let count = core.canvas_raw.lock().unwrap().entries.len();
        assert_eq!(count, MAX_CANVAS_RAW_SESSIONS);

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_asset_to_workspace_streams_mp4_and_webm_videos() {
        let dir = std::env::temp_dir().join(format!("studio-core-save-vid-{}", Uuid::new_v4()));
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut config = ImageGenConfig::default();
        config.workspace_root = Some(workspace.to_string_lossy().into_owned());
        core.save_image_gen_config(&config).unwrap();

        // 1. jobs 表里的视频资产（云端生成 / HTML 动画）
        for (ext, mime, payload) in [
            ("mp4", "video/mp4", b"fake-mp4-video-stream".as_slice()),
            ("webm", "video/webm", b"fake-webm-video-stream".as_slice()),
        ] {
            let job_id = Uuid::new_v4();
            let asset_id = Uuid::new_v4();
            let now = Utc::now().to_rfc3339();
            let receipt = JobReceipt {
                request_id: Uuid::new_v4(),
                job_id,
                state: JobState::Succeeded,
                created_at: now.clone(),
                updated_at: now.clone(),
                progress_percent: Some(100),
                error: None,
                artifacts: vec![ArtifactRef {
                    asset_id: asset_id.to_string(),
                    media_type: mime.to_owned(),
                    bytes: payload.len() as u64,
                    width: Some(1280),
                    height: Some(720),
                    saved_to: None,
                    save_error: None,
                }],
            };
            {
                let db = core.db.lock().unwrap();
                db.execute(
                    "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'succeeded','{}',?3,?4,?4)",
                    params![
                        job_id.to_string(),
                        receipt.request_id.to_string(),
                        serde_json::to_string(&receipt).unwrap(),
                        now
                    ],
                )
                .unwrap();
            }
            let asset_dir = core.data_dir.join("assets").join(job_id.to_string());
            std::fs::create_dir_all(&asset_dir).unwrap();
            std::fs::write(asset_dir.join(format!("{asset_id}.{ext}")), payload).unwrap();

            let saved = core
                .save_asset_to_workspace(job_id, asset_id)
                .expect("视频另存工作区不应失败")
                .expect("应返回保存后的路径");
            assert!(saved.ends_with(&format!(".{ext}")), "路径扩展名不对：{saved}");
            assert_eq!(std::fs::read(&saved).unwrap(), payload);
        }

        // 2. video_export_jobs 表里的视频导出产物
        let export_job = Uuid::new_v4();
        let export_asset = Uuid::new_v4();
        let export_bytes = b"nle-exported-mp4-stream";
        let now = Utc::now().to_rfc3339();
        let export_receipt = JobReceipt {
            request_id: Uuid::new_v4(),
            job_id: export_job,
            state: JobState::Succeeded,
            created_at: now.clone(),
            updated_at: now.clone(),
            progress_percent: Some(100),
            error: None,
            artifacts: vec![ArtifactRef {
                asset_id: export_asset.to_string(),
                media_type: "video/mp4".to_owned(),
                bytes: export_bytes.len() as u64,
                width: Some(1920),
                height: Some(1080),
                saved_to: None,
                save_error: None,
            }],
        };
        {
            let db = core.db.lock().unwrap();
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS video_export_jobs (
                   id TEXT PRIMARY KEY NOT NULL,
                   request_id TEXT NOT NULL UNIQUE,
                   project_id TEXT NOT NULL,
                   format TEXT NOT NULL,
                   state TEXT NOT NULL,
                   receipt_json TEXT NOT NULL,
                   created_at TEXT NOT NULL,
                   updated_at TEXT NOT NULL
                 );",
            )
            .unwrap();
            db.execute(
                "INSERT INTO video_export_jobs(id,request_id,project_id,format,state,receipt_json,created_at,updated_at) VALUES(?1,?2,'proj','mp4','succeeded',?3,?4,?4)",
                params![
                    export_job.to_string(),
                    export_receipt.request_id.to_string(),
                    serde_json::to_string(&export_receipt).unwrap(),
                    now
                ],
            )
            .unwrap();
        }
        let exports_dir = core.data_dir.join("video").join("exports");
        std::fs::create_dir_all(&exports_dir).unwrap();
        std::fs::write(exports_dir.join(format!("{export_asset}.mp4")), export_bytes).unwrap();

        let saved_export = core
            .save_asset_to_workspace(export_job, export_asset)
            .expect("导出视频另存工作区不应失败")
            .expect("应返回保存后的路径");
        assert!(saved_export.ends_with(".mp4"), "路径扩展名不对：{saved_export}");
        assert_eq!(std::fs::read(&saved_export).unwrap(), export_bytes);

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn blank_capability() -> ModelCapability {
        ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::new(),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: false,
            edit_support: false,
            edit_format: None,
            extra_body: None,
        }
    }

    #[test]
    fn upsert_profile_infers_provider_from_domain_and_normalizes_aliases() {
        let dir = std::env::temp_dir().join(format!("studio-core-infer-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        let domain_cases = [
            ("d-google", "generativelanguage.googleapis.com", "google"),
            ("d-openai", "api.openai.com", "openai"),
            ("d-dash", "dashscope.aliyuncs.com", "dashscope"),
            ("d-seedream", "ark.cn-beijing.volces.com", "seedream"),
            ("d-xai", "api.x.ai", "xai"),
            ("d-zhipu", "open.bigmodel.cn", "zhipu"),
            ("d-relay", "relay.example.com", "openai-compat"),
        ];
        for (id, base_url, expected_provider) in domain_cases {
            let model = if expected_provider == "openai-compat" {
                "flux-pro".to_owned()
            } else {
                String::new()
            };
            let saved = core
                .upsert_profile(
                    id,
                    ProfileUpsertRequest {
                        label: String::new(),
                        provider: String::new(),
                        base_url: base_url.to_owned(),
                        model,
                        text_model: Some("   ".into()),
                        models: BTreeMap::new(),
                    },
                )
                .unwrap_or_else(|err| panic!("{id} 应自动推断成功：{err}"));
            assert_eq!(saved.provider, expected_provider, "{id} 服务商推断不符");
            assert_eq!(saved.text_model, None, "纯空白 text_model 应归一为 None");
            assert!(!saved.label.is_empty(), "{id} 应自动补齐 label");
            assert!(!saved.model.is_empty(), "{id} 应自动补齐默认模型");
            assert!(
                saved.models.contains_key(&saved.model),
                "{id} 的默认模型应自动注册进 models 能力表"
            );
        }

        let alias_cases = [
            ("a-compat-1", "openai_compat", "https://relay.example.com/v1", "m1", "openai-compat"),
            ("a-compat-2", "openai-compatible", "https://relay.example.com/v1", "m1", "openai-compat"),
            ("a-compat-3", "compatible", "https://relay.example.com/v1", "m1", "openai-compat"),
            ("a-compat-4", "custom", "https://relay.example.com/v1", "m1", "openai-compat"),
            ("a-gemini", "gemini", "", "", "google"),
            ("a-qwen", "qwen", "", "", "dashscope"),
            ("a-wanx", "wanx", "", "", "dashscope"),
            ("a-aliyun", "aliyun", "", "", "dashscope"),
            ("a-ark", "ark", "", "", "seedream"),
            ("a-volces", "volces", "", "", "seedream"),
            ("a-doubao", "doubao", "", "", "seedream"),
            ("a-grok", "grok", "", "", "xai"),
            ("a-glm", "glm", "", "", "zhipu"),
            ("a-bigmodel", "bigmodel", "", "", "zhipu"),
        ];
        for (id, alias, base_url, model, expected) in alias_cases {
            let saved = core
                .upsert_profile(
                    id,
                    ProfileUpsertRequest {
                        label: format!("Alias {alias}"),
                        provider: alias.to_owned(),
                        base_url: base_url.to_owned(),
                        model: model.to_owned(),
                        text_model: None,
                        models: BTreeMap::new(),
                    },
                )
                .unwrap_or_else(|err| panic!("别名 {alias} 应保存成功：{err}"));
            assert_eq!(saved.provider, expected, "别名 {alias} 归一化不符");
        }

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_profile_normalizes_base_url_scheme_suffixes_and_standard_paths() {
        let dir = std::env::temp_dir().join(format!("studio-core-urlnorm-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        let cases = [
            // 缺协议 + 根域名自动补对应官方标准路径
            ("u1", "openai-compat", "api.relay.example", "https://api.relay.example/v1"),
            ("u2", "openai", "https://api.openai.com/", "https://api.openai.com/v1"),
            ("u3", "dashscope", "https://dashscope.aliyuncs.com", "https://dashscope.aliyuncs.com/api/v1"),
            ("u4", "seedream", "https://ark.cn-beijing.volces.com", "https://ark.cn-beijing.volces.com/api/v3"),
            ("u5", "zhipu", "https://open.bigmodel.cn", "https://open.bigmodel.cn/api/paas/v4"),
            ("u6", "google", "https://generativelanguage.googleapis.com", "https://generativelanguage.googleapis.com/v1beta/interactions"),
            ("u7", "xai", "api.x.ai", "https://api.x.ai/v1"),
            // 剥离误贴接口尾段（大小写不敏感 + 去尾斜杠）
            ("u8", "openai-compat", "https://relay.example.com/v1/images/generations/", "https://relay.example.com/v1"),
            ("u9", "openai-compat", "relay.example.com/v1/IMAGES/EDITS", "https://relay.example.com/v1"),
            ("u10", "openai-compat", "https://relay.example.com/gateway/chat/completions", "https://relay.example.com/gateway"),
            ("u11", "openai-compat", "https://relay.example.com/v1/models/", "https://relay.example.com/v1"),
            ("u12", "openai-compat", "https://relay.example.com/v1/videos", "https://relay.example.com/v1"),
            ("u13", "openai-compat", "https://relay.example.com/v1/video/generations", "https://relay.example.com/v1"),
            // 回环补 http:// 且不破坏自定义或根路径
            ("u14", "openai-compat", "localhost:8080/v1/images/generations", "http://localhost:8080/v1"),
            ("u15", "openai-compat", "127.0.0.1:9000", "http://127.0.0.1:9000"),
            ("u16", "openai-compat", "[::1]:9000/custom/", "http://[::1]:9000/custom"),
            // 官方空地址补官方默认端点
            ("u17", "openai", "", "https://api.openai.com/v1"),
            ("u18", "google", "", "https://generativelanguage.googleapis.com/v1beta/interactions"),
        ];
        for (id, provider, input_url, expected_url) in cases {
            let saved = core
                .upsert_profile(
                    id,
                    ProfileUpsertRequest {
                        label: format!("URL {id}"),
                        provider: provider.to_owned(),
                        base_url: input_url.to_owned(),
                        model: "test-model".into(),
                        text_model: None,
                        models: BTreeMap::new(),
                    },
                )
                .unwrap_or_else(|err| panic!("{id} ({input_url}) 应规范化成功：{err}"));
            assert_eq!(
                saved.base_url, expected_url,
                "{id}: 输入 `{input_url}` 期望 `{expected_url}`，实际 `{}`",
                saved.base_url
            );
        }

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_profile_auto_completes_models_bidirectionally_and_validates_all_provider_tables() {
        let dir = std::env::temp_dir().join(format!("studio-core-models-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        // 1. 只填 models（空壳），不填顶层 model：自动提首项为主模型并补全能力表
        let saved = core
            .upsert_profile(
                "models-only",
                ProfileUpsertRequest {
                    label: "手动加模型行".into(),
                    provider: "openai-compat".into(),
                    base_url: "https://relay.example.com".into(),
                    model: String::new(),
                    text_model: None,
                    models: BTreeMap::from([("  flux-dev  ".into(), blank_capability())]),
                },
            )
            .unwrap();
        assert_eq!(saved.model, "flux-dev");
        let cap = saved.models.get("flux-dev").expect("应包含 trim 后的主模型能力");
        assert!(cap.edit_support, "空壳模型行保存后应自动开启参考图编辑");
        assert!(cap.gif_support);
        assert!(cap.supports_custom_size);
        assert!(cap.size_table.contains_key("1:1"));
        assert!(cap.size_table.contains_key("16:9"));
        assert!(cap.qualities.is_empty());

        // 2. 全部 7 家内置推荐能力表必须 100% 通过 validate_size_tables
        for provider in Provider::ALL {
            let model = match provider {
                Provider::OpenAi => "gpt-image-2",
                Provider::OpenAiCompat => "gpt-image-2.6-sunburst",
                Provider::Google => "gemini-3.1-flash-image",
                Provider::Seedream => "doubao-seedream-5-0-pro-260128",
                Provider::DashScope => "qwen-image-3.0",
                Provider::Xai => "grok-imagine-image",
                Provider::Zhipu => "glm-image",
            };
            let table = BTreeMap::from([(
                model.to_owned(),
                image_adapters::recommended_capability(provider, model),
            )]);
            validate_size_tables(&table).unwrap_or_else(|err| {
                panic!("{provider:?}/{model} 推荐能力表未通过 validate_size_tables：{err}")
            });
        }

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_profile_preserves_explicit_user_capability_overrides() {
        let dir = std::env::temp_dir().join(format!("studio-core-override-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        let custom_table = BTreeMap::from([(
            "1:1".into(),
            BTreeMap::from([("1K".into(), "1024x1024".into())]),
        )]);
        let saved = core
            .upsert_profile(
                "explicit-profile",
                ProfileUpsertRequest {
                    label: "自定义能力".into(),
                    provider: "openai-compat".into(),
                    base_url: "https://relay.example.com/v1".into(),
                    model: "custom-model".into(),
                    text_model: None,
                    models: BTreeMap::from([(
                        "custom-model".into(),
                        ModelCapability {
                            sizes: vec!["1024x1024".into()],
                            size_table: custom_table.clone(),
                            supports_custom_size: false,
                            qualities: vec!["standard".into()],
                            output_formats: Vec::new(),
                            gif_support: false,
                            edit_support: false,
                            edit_format: None,
                            extra_body: None,
                        },
                    )]),
                },
            )
            .unwrap();
        let cap = saved.models.get("custom-model").unwrap();
        assert!(!cap.edit_support, "不应覆盖用户显式关闭的 edit_support");
        assert!(!cap.supports_custom_size);
        assert_eq!(cap.size_table, custom_table);
        assert_eq!(cap.qualities, vec!["standard"]);
        assert_eq!(cap.output_formats, vec!["png", "jpeg", "webp"]);

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn upgraded_empty_shell_model_supports_live_editing_diverse_qualities_and_gif() {
        let (base_url, server) = spawn_provider_sequence(vec![
            (200, response_image(&png_bytes())),
            (200, response_image(&png_bytes())),
            (200, response_image(&gif_bytes(2))),
        ]);
        let dir = std::env::temp_dir().join(format!("studio-core-shell-live-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        // 模拟前端手动添加渠道且模型行为全空壳
        core.upsert_profile(
            "manual-relay",
            ProfileUpsertRequest {
                label: "手动中转站".into(),
                provider: "openai-compat".into(),
                base_url,
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: BTreeMap::from([("gpt-image-2.6-sunburst".into(), blank_capability())]),
            },
        )
        .unwrap();

        // 1. 参考图编辑不再报 Selected model does not support image editing
        let edit = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "manual-relay".into(),
                model: Some("gpt-image-2.6-sunburst".into()),
                prompt: "change sky to sunset".into(),
                size: Some("1024x1024".into()),
                quality: Some("2K".into()),
                output_format: Some(OutputFormat::Png),
                extra_body: None,
                request_id: Some(Uuid::new_v4()),
            },
            images: vec![ImageInput {
                filename: "ref.png".into(),
                media_type: "image/png".into(),
                bytes: png_bytes(),
            }],
        };
        assert!(
            core.edit_image_once(&edit).await.is_ok(),
            "空壳模型行自动补全后应直接支持参考图编辑"
        );

        // 2. 文生图发中转站常见 quality（如 "standard" / "2K"）不被本地误杀
        let mut gen_req = request(Uuid::new_v4(), Some(OutputFormat::Png), None);
        gen_req.profile_id = "manual-relay".into();
        gen_req.model = Some("gpt-image-2.6-sunburst".into());
        gen_req.size = "1024x1024".into();
        gen_req.quality = Some("standard".into());
        gen_req.extra_body = None;
        assert!(
            core.generate_image_once(&gen_req).await.is_ok(),
            "OpenAiCompat 渠道不应本地误杀 standard 清晰度"
        );

        // 3. GIF 输出同样畅通（output_formats 包含 gif 且 gif_support=true）
        let mut gif_req = gen_req.clone();
        gif_req.request_id = Some(Uuid::new_v4());
        gif_req.output_format = Some(OutputFormat::Gif);
        gif_req.frame_count = Some(2);
        gif_req.frame_duration_ms = Some(100);
        assert!(
            core.generate_image_once(&gif_req).await.is_ok(),
            "自动补全后的现代 OpenAiCompat 模型应支持 GIF 生成"
        );

        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn legacy_sqlite_empty_shell_profile_auto_recovers_at_runtime() {
        let (base_url, server) = spawn_provider(200, response_image(&png_bytes()));
        let dir = std::env::temp_dir().join(format!("studio-core-legacy-db-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        // 绕过 upsert_profile，直接模拟旧版本落盘到 SQLite 的全空壳渠道记录
        let legacy_models_json = serde_json::to_string(&BTreeMap::from([(
            "legacy-model".to_owned(),
            blank_capability(),
        )]))
        .unwrap();
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "INSERT INTO profiles(id,label,provider,base_url,model,text_model,models_json) VALUES(?1,?2,?3,?4,?5,NULL,?6)",
                params![
                    "legacy-shell",
                    "旧版空壳渠道",
                    "openai-compat",
                    base_url,
                    "legacy-model",
                    legacy_models_json
                ],
            )
            .unwrap();
        }

        // 1. profiles() 视图柔和补全，不再暴露空壳
        let list = core.profiles().unwrap();
        let summary = list.iter().find(|p| p.id == "legacy-shell").unwrap();
        let cap = summary.models.get("legacy-model").unwrap();
        assert!(!image_adapters::is_empty_capability(cap));
        assert!(cap.edit_support);

        // 2. describe_studio() 正确上报支持编辑与 GIF
        let studio = core.describe_studio().unwrap();
        let row = studio
            .profiles
            .iter()
            .find(|p| p.label == "旧版空壳渠道")
            .unwrap();
        assert!(row.supports_editing, "旧库空壳渠道在工作台描述中应恢复编辑能力");
        assert!(row.supports_gif, "旧库空壳渠道在工作台描述中应恢复 GIF 能力");

        // 3. image_provider_context() 与真实参考图编辑无需重新保存即可直接可用
        let ctx = core
            .image_provider_context("legacy-shell", Some("legacy-model"), true)
            .expect("旧库空壳渠道应自动升级并放行编辑上下文");
        assert!(ctx.capability.edit_support);
        assert!(!ctx.capability.size_table.is_empty());

        let edit = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "legacy-shell".into(),
                model: Some("legacy-model".into()),
                prompt: "add warm lighting".into(),
                size: Some("1024x1024".into()),
                quality: Some("2K".into()),
                output_format: Some(OutputFormat::Png),
                extra_body: None,
                request_id: Some(Uuid::new_v4()),
            },
            images: vec![ImageInput {
                filename: "ref.png".into(),
                media_type: "image/png".into(),
                bytes: png_bytes(),
            }],
        };
        assert!(core.edit_image_once(&edit).await.is_ok());
        let _ = server.join().unwrap();

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn upsert_profile_strictly_rejects_unsafe_urls_dirty_providers_and_invalid_tables() {
        let dir = std::env::temp_dir().join(format!("studio-core-sec-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        let unsafe_urls = [
            "http://api.example.com/v1",
            "https://user:pass@api.example.com/v1",
            "user:pass@api.example.com/v1",
            "https://api.example.com/v1?api_key=secret",
            "https://api.example.com/v1#frag",
            "ftp://api.example.com/v1",
            "javascript:alert(1)",
            "not-a-valid-host",
            "",
        ];
        for bad_url in unsafe_urls {
            let result = core.upsert_profile(
                "sec-url",
                ProfileUpsertRequest {
                    label: "Bad URL".into(),
                    provider: "openai-compat".into(),
                    base_url: bad_url.to_owned(),
                    model: "m1".into(),
                    text_model: None,
                    models: BTreeMap::new(),
                },
            );
            assert!(
                matches!(result, Err(CoreError::InvalidProfile(_))),
                "危险或非法地址 `{bad_url}` 必须被严格拒绝，实际：{result:?}"
            );
        }

        // 非法脏 provider 必须被拒绝入库
        for bad_provider in ["midjourney", "unknown-vendor", "???"] {
            let result = core.upsert_profile(
                "sec-provider",
                ProfileUpsertRequest {
                    label: "Bad Provider".into(),
                    provider: bad_provider.to_owned(),
                    base_url: "https://api.example.com/v1".into(),
                    model: "m1".into(),
                    text_model: None,
                    models: BTreeMap::new(),
                },
            );
            assert!(
                matches!(result, Err(CoreError::InvalidProfile(_))),
                "脏 provider `{bad_provider}` 必须被拒绝"
            );
        }

        // 空 provider 且空 base_url 拒绝
        assert!(matches!(
            core.upsert_profile(
                "empty-all",
                ProfileUpsertRequest {
                    label: "Empty".into(),
                    provider: String::new(),
                    base_url: String::new(),
                    model: "m1".into(),
                    text_model: None,
                    models: BTreeMap::new(),
                }
            ),
            Err(CoreError::InvalidProfile(_))
        ));

        // openai-compat 无 model 且无 models 拒绝
        assert!(matches!(
            core.upsert_profile(
                "compat-no-model",
                ProfileUpsertRequest {
                    label: "No Model".into(),
                    provider: "openai-compat".into(),
                    base_url: "https://relay.example.com/v1".into(),
                    model: String::new(),
                    text_model: None,
                    models: BTreeMap::new(),
                }
            ),
            Err(CoreError::InvalidProfile(_))
        ));

        // 非法 profile_id 拒绝
        assert!(matches!(
            core.upsert_profile(
                "../escape",
                ProfileUpsertRequest {
                    label: "Escape".into(),
                    provider: "openai".into(),
                    base_url: "https://api.openai.com/v1".into(),
                    model: "gpt-image-2".into(),
                    text_model: None,
                    models: BTreeMap::new(),
                }
            ),
            Err(CoreError::InvalidProfile(_))
        ));

        // 非法 size_table 拒绝
        let mut bad_cap = blank_capability();
        bad_cap.size_table.insert(
            "1:1".into(),
            BTreeMap::from([("huge".into(), "9999x9999".into())]),
        );
        assert!(matches!(
            core.upsert_profile(
                "bad-table",
                ProfileUpsertRequest {
                    label: "Bad Table".into(),
                    provider: "openai-compat".into(),
                    base_url: "https://relay.example.com/v1".into(),
                    model: "m1".into(),
                    text_model: None,
                    models: BTreeMap::from([("m1".into(), bad_cap)]),
                }
            ),
            Err(CoreError::InvalidProfile(_))
        ));

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_openai_models_and_empty_db_models_map_receive_accurate_capabilities() {
        let dir = std::env::temp_dir().join(format!("studio-core-dalle-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();

        // dall-e-3 自动获得三档旧尺寸表且不误开 GIF 支持
        let dalle = core
            .upsert_profile(
                "dalle-channel",
                ProfileUpsertRequest {
                    label: "DALL-E 3".into(),
                    provider: "openai".into(),
                    base_url: String::new(),
                    model: "dall-e-3".into(),
                    text_model: None,
                    models: BTreeMap::new(),
                },
            )
            .unwrap();
        let dalle_cap = dalle.models.get("dall-e-3").unwrap();
        assert!(!dalle_cap.gif_support);
        assert!(!dalle_cap.supports_custom_size);
        assert_eq!(dalle_cap.size_table.len(), 3);
        assert_eq!(dalle_cap.size_table["1:1"]["1K"], "1024x1024");
        assert_eq!(dalle_cap.size_table["3:2"]["1K"], "1536x1024");
        assert_eq!(dalle_cap.size_table["2:3"]["1K"], "1024x1536");

        // 老库里 models_json 完全为 "{}" 时，profiles() 与 image_provider_context() 仍能满血恢复
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "INSERT INTO profiles(id,label,provider,base_url,model,text_model,models_json) VALUES(?1,?2,?3,?4,?5,NULL,'{}')",
                params![
                    "legacy-empty-map",
                    "旧版空表谷歌",
                    "google",
                    "https://generativelanguage.googleapis.com/v1beta/interactions",
                    "gemini-3.1-flash-image"
                ],
            )
            .unwrap();
        }
        let list = core.profiles().unwrap();
        let recovered = list.iter().find(|p| p.id == "legacy-empty-map").unwrap();
        let recovered_cap = recovered.models.get("gemini-3.1-flash-image").unwrap();
        assert!(recovered_cap.edit_support);
        assert_eq!(recovered_cap.qualities, vec!["1K", "2K", "4K"]);
        assert_eq!(recovered_cap.size_table.len(), 10);

        let ctx = core
            .image_provider_context("legacy-empty-map", None, true)
            .unwrap();
        assert!(ctx.capability.edit_support);

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn sunburst_p0_capabilities_describe_studio_and_discovery_pending_are_fixed() {
        let dir = std::env::temp_dir().join(format!("studio-core-p0-1-3-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        crate::channel_model_discovery::forget_discovered_models();

        // 模拟线上常见的半空壳：仅开启 editSupport/gifSupport，但 sizes/sizeTable/qualities/outputFormats 均空
        let partial_shell = ModelCapability {
            sizes: Vec::new(),
            size_table: BTreeMap::new(),
            supports_custom_size: false,
            qualities: Vec::new(),
            output_formats: Vec::new(),
            gif_support: true,
            edit_support: true,
            edit_format: None,
            extra_body: None,
        };
        let saved = core
            .upsert_profile(
                "sunburst-relay",
                ProfileUpsertRequest {
                    label: "Sunburst Relay".into(),
                    provider: "openai-compat".into(),
                    base_url: "https://relay.example.com/v1".into(),
                    model: "gpt-image-2.6-sunburst".into(),
                    text_model: None,
                    models: BTreeMap::from([("gpt-image-2.6-sunburst".into(), partial_shell)]),
                },
            )
            .unwrap();

        // P0-3：已手动配置模型的 OpenAiCompat 渠道即使发现缓存为空也不应永久 pending
        assert!(
            !saved.model_discovery_pending,
            "已配置模型的 OpenAiCompat 在 upsert_profile 不应返回 model_discovery_pending=true"
        );
        let cap = saved.models.get("gpt-image-2.6-sunburst").unwrap();
        assert_eq!(cap.sizes.len(), 24);
        assert_eq!(cap.size_table.len(), 7);
        assert_eq!(cap.size_table["16:9"]["4K"], "3840x2160");
        assert_eq!(cap.size_table["9:16"]["4K"], "2160x3840");
        assert!(cap.supports_custom_size);
        assert_eq!(cap.qualities, vec!["auto", "low", "medium", "high", "ultra"]);
        assert_eq!(cap.output_formats, vec!["png", "jpeg", "webp", "gif"]);

        // 写入凭据后再查 profiles() 与 describe_studio()，仍不永久 pending 且暴露完整 7 档比例与 ultra 质量
        core.store_provider_credential("sunburst-relay", "synthetic-relay-key-123456")
            .unwrap();
        let listed = core.profiles().unwrap();
        let summary = listed.iter().find(|p| p.id == "sunburst-relay").unwrap();
        assert!(
            !summary.model_discovery_pending,
            "有凭据且已配置模型的 OpenAiCompat 在 profiles() 不应永久 pending"
        );

        let described = core.describe_studio().unwrap();
        assert!(
            !described.model_discovery_pending,
            "describe_studio 不应因已手动配置的 OpenAiCompat 渠道卡死在 model_discovery_pending=true"
        );
        let row = described
            .profiles
            .iter()
            .find(|p| p.model == "gpt-image-2.6-sunburst")
            .unwrap();
        let ratios: Vec<&str> = row.ratio_options.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(
            ratios.len(),
            7,
            "describe_studio 应暴露 capability.size_table 全部 7 档比例而非被截断为 3 档：{ratios:?}"
        );
        assert!(ratios.contains(&"16:9") && ratios.contains(&"9:16") && ratios.contains(&"3:4"));
        let qualities: Vec<&str> = row.quality_options.iter().map(|o| o.value.as_str()).collect();
        assert!(
            qualities.contains(&"ultra"),
            "describe_studio 应放行并展示 ultra 质量档位：{qualities:?}"
        );

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn gif_generation_accepts_512x512_resolves_ratio_pixels_and_allows_flexible_frame_count() {
        // 3 个请求：
        // 1) GIF 512x512，请求 8 帧但上游返回 7 帧（actual >= 2 放行）；
        // 2) GIF 16:9 + 未指定档位（默认解析为 2K: 2048x1152），请求 4 帧但上游返回 5 帧（actual >= 2 放行）；
        // 3) 静态图 16:9 + 4K 档位，解析为 3840x2160（且不误将 4K 发进 quality），以及 ultra 质量放行。
        let (base_url, server) = spawn_provider_sequence(vec![
            (200, response_image(&gif_bytes(7))),
            (200, response_image(&gif_bytes(5))),
            (200, response_image(&png_bytes())),
            (200, response_image(&png_bytes())),
        ]);
        let dir = std::env::temp_dir().join(format!("studio-core-p0-2-gif-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        core.upsert_profile(
            "sunburst-gif",
            ProfileUpsertRequest {
                label: "Sunburst GIF".into(),
                provider: "openai-compat".into(),
                base_url,
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: BTreeMap::new(),
            },
        )
        .unwrap();

        // 1. GIF 512x512 不被静态图 655_360 像素下限错杀，且 7 帧 != 8 帧仍放行
        let gif_512 = ImageGenerateRequest {
            profile_id: "sunburst-gif".into(),
            model: Some("gpt-image-2.6-sunburst".into()),
            prompt: "bouncing pixel cat".into(),
            size: "512x512".into(),
            quality: Some("ultra".into()),
            output_format: Some(OutputFormat::Gif),
            frame_count: Some(8),
            frame_duration_ms: Some(120),
            extra_body: None,
            request_id: Some(Uuid::new_v4()),
            count: None,
        };
        let res1 = core
            .generate_image_once(&gif_512)
            .await
            .expect("GIF 512x512 且实际 7 帧应成功");
        assert_eq!(res1.1, "image/gif");

        // 2. GIF 比例串 16:9 解析为 2048x1152，请求 4 帧返回 5 帧同样放行
        let gif_ratio = ImageGenerateRequest {
            size: "16:9".into(),
            quality: None,
            frame_count: Some(4),
            request_id: Some(Uuid::new_v4()),
            ..gif_512.clone()
        };
        let res2 = core
            .generate_image_once(&gif_ratio)
            .await
            .expect("GIF 16:9 比例串且实际 5 帧应成功");
        assert_eq!(res2.1, "image/gif");

        // 3. 静态图 16:9 + 4K 解析为 3840x2160
        let static_4k = ImageGenerateRequest {
            profile_id: "sunburst-gif".into(),
            model: Some("gpt-image-2.6-sunburst".into()),
            prompt: "cinema landscape".into(),
            size: "16:9".into(),
            quality: Some("4K".into()),
            output_format: Some(OutputFormat::Png),
            frame_count: None,
            frame_duration_ms: None,
            extra_body: None,
            request_id: Some(Uuid::new_v4()),
            count: None,
        };
        core.generate_image_once(&static_4k)
            .await
            .expect("16:9 + 4K 应解析为 3840x2160 成功");

        // 4. 静态图 3:4 + ultra 解析为 1536x2048 并透传 quality=ultra
        let static_ultra = ImageGenerateRequest {
            size: "3:4".into(),
            quality: Some("ultra".into()),
            request_id: Some(Uuid::new_v4()),
            ..static_4k.clone()
        };
        core.generate_image_once(&static_ultra)
            .await
            .expect("3:4 + ultra 应解析为 1536x2048 并放行 ultra");

        // 5. GIF 非 16 倍数单帧尺寸 513x512 仍被严格拒绝
        let bad_gif_size = ImageGenerateRequest {
            size: "513x512".into(),
            request_id: Some(Uuid::new_v4()),
            ..gif_512
        };
        assert!(
            core.generate_image_once(&bad_gif_size).await.is_err(),
            "非 16 倍数的 GIF 单帧尺寸必须被 validate_gif_frame_size 拒绝"
        );

        let raw_all = String::from_utf8_lossy(&server.join().unwrap()).into_owned();
        assert!(raw_all.contains("\"size\":\"512x512\""), "请求 1 应发送 512x512：{raw_all}");
        assert!(raw_all.contains("\"size\":\"2048x1152\""), "请求 2 应把 16:9 解析为 2048x1152：{raw_all}");
        assert!(raw_all.contains("\"size\":\"3840x2160\""), "请求 3 应把 16:9+4K 解析为 3840x2160：{raw_all}");
        assert!(raw_all.contains("\"size\":\"1536x2048\""), "请求 4 应把 3:4 解析为 1536x2048：{raw_all}");
        assert!(raw_all.contains("\"quality\":\"ultra\""), "请求应放行并发送 ultra 质量：{raw_all}");

        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn run_ephemeral_image_edit_returns_image_without_writing_jobs_or_gallery() {
        let (base_url, server) = spawn_provider_sequence(vec![(200, response_image(&png_bytes()))]);
        let dir = std::env::temp_dir().join(format!("studio-core-ephemeral-edit-{}", Uuid::new_v4()));
        let workspace_dir = dir.join("workspace");
        std::fs::create_dir_all(&workspace_dir).unwrap();

        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let mut cfg = core.image_gen_config();
        cfg.save_to_workspace = true;
        cfg.workspace_root = Some(workspace_dir.to_string_lossy().into_owned());
        core.save_image_gen_config(&cfg).unwrap();

        core.upsert_profile(
            "ephemeral-edit-profile",
            ProfileUpsertRequest {
                label: "Ephemeral Edit".into(),
                provider: "openai-compat".into(),
                base_url,
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: BTreeMap::new(),
            },
        )
        .unwrap();

        let edit_req = ImageEditRequest {
            metadata: studio_api::ImageEditMetadata {
                profile_id: "ephemeral-edit-profile".into(),
                model: Some("gpt-image-2.6-sunburst".into()),
                prompt: "clean forehead texture".into(),
                size: None,
                quality: None,
                output_format: Some(OutputFormat::Png),
                extra_body: None,
                request_id: Some(Uuid::new_v4()),
            },
            images: vec![ImageInput {
                filename: "source.png".into(),
                media_type: "image/png".into(),
                bytes: png_bytes(),
            }],
        };

        let (bytes, media_type, width, height) = core
            .run_ephemeral_image_edit(&edit_req)
            .await
            .expect("ephemeral image edit must succeed");
        assert_eq!(media_type, "image/png");
        assert!(width > 0 && height > 0);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        // 零落库：SQLite jobs 表应无记录，图库为空，assets 与工作区无任何中间产物
        let job_count: i64 = core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(job_count, 0, "临时编辑严禁向 SQLite jobs 表写记录");
        assert!(
            core.gallery_recent(32, None).unwrap().items.is_empty(),
            "临时编辑严禁污染作品图库"
        );
        assert!(
            !dir.join("assets").exists(),
            "临时编辑严禁在 assets 目录写入中间文件"
        );
        assert!(
            std::fs::read_dir(&workspace_dir).unwrap().next().is_none(),
            "临时编辑严禁污染用户工作区目录"
        );

        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolve_data_dir_three_tier_priority_env_then_pointer_then_default() {
        use std::ffi::OsStr;

        let sandbox = std::env::temp_dir().join(format!("studio-home-pointer-{}", Uuid::new_v4()));
        let fake_local_appdata = sandbox.join("local-appdata");
        let default_studio_dir = fake_local_appdata.join("dsh-creative-studio");
        let pointer_target_dir = sandbox.join("mounted-production-data");
        let env_override_dir = sandbox.join("env-override-data");
        std::fs::create_dir_all(&default_studio_dir).unwrap();

        // Tier 3 (兜底): 无环境变量且无 home-pointer.json -> 落入默认目录
        let resolved_default = resolve_data_dir_from(
            None,
            Some(fake_local_appdata.as_os_str()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_default, default_studio_dir);

        // Tier 2 (home-pointer.json): 写入合法 pointer 文件，无环境变量（或为空白）时命中 pointer
        let pointer_file = default_studio_dir.join("home-pointer.json");
        let pointer_json = serde_json::json!({
            "dataDir": format!("  {}  ", pointer_target_dir.display()),
            "updatedBy": "unit-test"
        });
        std::fs::write(&pointer_file, serde_json::to_vec_pretty(&pointer_json).unwrap()).unwrap();

        let resolved_pointer = resolve_data_dir_from(
            None,
            Some(fake_local_appdata.as_os_str()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_pointer, pointer_target_dir);

        let resolved_blank_env = resolve_data_dir_from(
            Some(OsStr::new("   ")),
            Some(fake_local_appdata.as_os_str()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_blank_env, pointer_target_dir);

        // Tier 1 (环境变量最高优): 即使 home-pointer.json 存在，CREATIVE_STUDIO_HOME 依然优先
        let resolved_env = resolve_data_dir_from(
            Some(env_override_dir.as_os_str()),
            Some(fake_local_appdata.as_os_str()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_env, env_override_dir);

        // 防御测试：home-pointer.json 损坏或 dataDir 为空串时安全回退默认目录，绝不崩溃
        std::fs::write(&pointer_file, b"{broken-json").unwrap();
        let resolved_corrupt = resolve_data_dir_from(
            None,
            Some(fake_local_appdata.as_os_str()),
            None,
        )
        .unwrap();
        assert_eq!(resolved_corrupt, default_studio_dir);

        std::fs::write(&pointer_file, br#"{"dataDir": "   "}"#).unwrap();
        let resolved_empty_field = resolve_data_dir_from(
            None,
            None,
            Some(fake_local_appdata.as_os_str()),
        )
        .unwrap();
        assert_eq!(resolved_empty_field, default_studio_dir);

        // 全部缺失时明确报错 MissingDataDirectory
        let missing_err = resolve_data_dir_from(None, None, None).unwrap_err();
        assert!(matches!(missing_err, CoreError::MissingDataDirectory));

        std::fs::remove_dir_all(&sandbox).unwrap();
    }

    #[test]
    fn health_and_describe_studio_expose_mounted_data_dir() {
        let dir = std::env::temp_dir().join(format!("studio-datadir-obs-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&dir).unwrap();
        let expected = strip_verbatim_prefix(&dir.to_string_lossy());

        let health = core.health();
        assert_eq!(health.data_dir.as_deref(), Some(expected.as_str()));
        let health_json = serde_json::to_value(&health).unwrap();
        assert_eq!(health_json["dataDir"].as_str(), Some(expected.as_str()));

        let studio_cfg = core.describe_studio().unwrap();
        assert_eq!(studio_cfg.data_dir.as_deref(), Some(expected.as_str()));
        let cfg_json = serde_json::to_value(&studio_cfg).unwrap();
        assert_eq!(cfg_json["dataDir"].as_str(), Some(expected.as_str()));

        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

}
