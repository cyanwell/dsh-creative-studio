use reqwest::{Method, Url, blocking::{Client, multipart}};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io::{Cursor, Read}, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use zeroize::Zeroizing;

pub const DEFAULT_ORIGIN: &str = "http://127.0.0.1:47321";

pub trait CredentialProvider: Send + Sync {
    fn pairing_token(&self) -> Option<zeroize::Zeroizing<String>>;
}

#[derive(Clone, Debug)]
pub struct ApiReply {
    pub http_status: u16,
    pub body: Value,
    pub request_id: Option<String>,
    pub downloaded_asset: Option<DownloadedAsset>,
    pub thumbnail_preview: Option<PreviewPixels>,
}


#[derive(Clone, Debug)]
pub struct DownloadedAsset {
    pub job_id: String,
    pub asset_id: String,
    pub media_type: String,
    pub file_name: String,
    pub temp_path: PathBuf,
    pub byte_len: usize,
    pub is_gif: bool,
    pub preview: Option<PreviewPixels>,
}

#[derive(Clone, Debug)]
pub struct PreviewPixels {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryItem {
    pub job_id: String,
    pub asset_id: String,
    pub media_type: String,
    #[serde(default)]
    pub created_at: Value,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// 生成时用的提示词（旧数据为空）
    #[serde(default)]
    pub prompt: Option<String>,
    /// 模型标识（旧数据为空）
    #[serde(default)]
    pub model: Option<String>,
    /// 是否已收藏
    #[serde(default)]
    pub favorite: bool,
}

/// 图库分页响应（对应 Core 的 /api/v1/gallery/page）。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryPage {
    #[serde(default)]
    pub items: Vec<GalleryItem>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub request_id: Option<String>,
}

impl ApiError {
    fn local(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            request_id: None,
        }
    }

    fn with_request_id(mut self, request_id: &str) -> Self {
        self.request_id = Some(request_id.to_owned());
        self
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default)]
    pub sizes: Vec<String>,
    #[serde(default)]
    pub size_table: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub supports_custom_size: bool,
    #[serde(default)]
    pub qualities: Vec<String>,
    #[serde(default)]
    pub output_formats: Vec<String>,
    #[serde(default)]
    pub gif_support: bool,
    #[serde(default)]
    pub edit_support: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub text_model: Option<String>,
    #[serde(default)]
    pub models: std::collections::BTreeMap<String, ModelCapabilities>,
    #[serde(default)]
    pub credential_configured: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileUpdate {
    pub label: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub text_model: Option<String>,
    pub models: std::collections::BTreeMap<String, ModelCapabilities>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageGenerationRequest {
    pub profile_id: String,
    pub model: String,
    pub prompt: String,
    pub size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_count: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_duration_ms: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<Value>,
    /// 一次生成几张（1–4）。对齐 dsh-image-gen：count>1 才下发该字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u8>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageEditMetadata {
    pub profile_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParseRequest {
    pub text: String,
    pub show_nsfw: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCompileRequest {
    pub draft: String,
    pub formats: Vec<String>,
    pub include_negative: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptExpandRequest {
    pub profile_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_model: Option<String>,
    pub prompt: String,
    pub nsfw: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DanfangOverridesRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ckpt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cfg: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipa_on: Option<bool>,
    /// 图生图的重绘幅度；后端 DanfangParams 早就有这个字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise: Option<f32>,
    /// 图生图的底图（ComfyUI input 目录里的文件名）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init_image: Option<String>,
    /// IPAdapter 的参考图（ComfyUI input 目录里的文件名）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipa_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipa_weight: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyGenerateRequest {
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// 丹房参数：只发跟默认值不同的字段，没改过就整个不发。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<DanfangOverridesRequest>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoProjectCreateRequest {
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum VideoEdit {
    Trim {
        clip_id: String,
        start_ms: u64,
        end_ms: u64,
    },
    Split {
        clip_id: String,
        at_ms: u64,
    },
    Reorder {
        clip_id: String,
        to_index: usize,
    },
    Delete {
        clip_id: String,
    },
    Zoom {
        scale: f32,
    },
}

pub enum ApiCall {
    Health,
    Capabilities,
    Profiles,
    GalleryRecent { limit: usize },
    /// 图库分页查询（游标 + 筛选）
    GalleryPage {
        limit: usize,
        cursor: Option<String>,
        media: Option<String>,
        query: Option<String>,
        favorite: Option<String>,
        /// 按模型/工作流精确筛选（丹房的工作流 id 就在 model 字段里）
        model: Option<String>,
    },
    /// 内置灵感提示词库（541 条，打包在 Core 里）
    Inspiration,
    /// 在灵感库里搜可复用提示词
    InspirationSearch { q: String, category: Option<String> },
    /// 把画布状态推给 Core（让模型知道画布上有什么）
    CanvasPush { session: String, payload: Value },
    /// 拉 Core 那边的画布摘要 —— 这是「模型眼中的画布」
    CanvasDigest { session: String },
    /// 拉 Core 最近保存的完整画布状态（接收 Agent 写入的设计板元素）
    CanvasGetState { session: String },
    /// 用还没保存的地址和密钥拉一次模型列表
    DiscoverModels { base_url: String, provider: Option<String>, api_key: Option<String> },
    /// 从图库删除一张作品（可选同时删工作区本地文件由 Core 决定）
    DeleteAsset { job_id: String, asset_id: String },
    /// 切换某张作品的收藏
    GalleryFavorite { asset_id: String },
    /// 网格缩略图；`edge` 决定 Core 输出的边长（默认 320）。
    /// 卡片实测显示宽度约 366 逻辑像素，320 会被放大发糊 —— 所以网格用 640。
    GalleryThumbnail { job_id: String, asset_id: String, edge: Option<u32> },
    /// 预览用的高清图（edge=1280）。网格仍用 GalleryThumbnail（320）。
    GalleryPreview { job_id: String, asset_id: String },
    /// 把一批作品打成 ZIP 存到本地。
    ///
    /// `asset_ids` 用 "jobId:assetId" 形状 —— 与缩略图端点同一套标识。
    /// 下载到 `destination` 而不是回传字节：ZIP 动辄几 MB，塞进进程内存再画没意义。
    GalleryZip {
        asset_ids: Vec<String>,
        destination: PathBuf,
    },
    SaveLocalAsset { source: PathBuf, destination: PathBuf },
    SaveProfile {
        id: String,
        profile: ProfileUpdate,
    },
    SaveProfileCredential {
        id: String,
        credential: Zeroizing<String>,
    },
    ClearProfileCredential {
        id: String,
    },
    GenerateImage(ImageGenerationRequest),
    EditImage {
        metadata: ImageEditMetadata,
        files: Vec<PathBuf>,
    },
    PromptCatalog,
    PromptImport {
        folder: PathBuf,
    },
    PromptParse(PromptParseRequest),
    PromptCompile(PromptCompileRequest),
    PromptExpand(PromptExpandRequest),
    ComfyStatus,
    ComfyAction {
        action: ComfyAction,
    },
    ComfyGenerate(ComfyGenerateRequest),
    /// 拉 ComfyUI 的模型 / 采样器 / 调度器清单
    ComfyOptions,
    ComfyHistory { prompt_id: String },
    ComfyImport { prompt_id: String },
    VideoProjects,
    VideoHardware,
    VideoPresets,
    VideoCreate(VideoProjectCreateRequest),
    VideoCreateExt {
        name: String,
        width: u32,
        height: u32,
        fps: u32,
    },
    VideoDeleteProject {
        project_id: String,
    },
    VideoUpload { file: PathBuf },
    VideoUploadAudio { file: PathBuf },
    VideoAddClip { project_id: String, media_id: String },
    VideoAttachGallery {
        project_id: String,
        job_id: String,
        asset_id: String,
        duration_ms: u64,
        ken_burns: String,
    },
    VideoEdit {
        project_id: String,
        edit: VideoEdit,
    },
    VideoEditJson {
        project_id: String,
        edit: Value,
    },
    VideoUndo {
        project_id: String,
    },
    VideoRedo {
        project_id: String,
    },
    VideoFrame {
        project_id: String,
        at_ms: u64,
    },
    VideoSetConfig {
        allow_export: bool,
    },
    VideoExport {
        project_id: String,
        format: String,
    },
    VideoGenerate {
        payload: Value,
    },
    HtmlAnimTemplates,
    HtmlAnimRender {
        payload: Value,
    },
    JobStatus {
        job_id: String,
    },
    DownloadAsset {
        job_id: String,
        asset_id: String,
    },
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComfyAction {
    Status,
    Start,
    Idle,
    Stop,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobReceipt {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub artifacts: Vec<JobArtifact>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobArtifact {
    #[serde(default)]
    pub asset_id: String,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub struct ApiClient {
    origin: String,
    client: Client,
    credentials: Arc<dyn CredentialProvider>,
}

impl ApiClient {
    pub fn new(origin: &str, credentials: Arc<dyn CredentialProvider>) -> Result<Self, ApiError> {
        let parsed = Url::parse(origin.trim())
            .map_err(|_| ApiError::local("invalid_origin", "请输入有效的 API 地址。"))?;
        let host = parsed.host_str().unwrap_or_default();
        let host = host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host);
        let loopback = host
            .parse::<IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
        if !loopback
            || !matches!(parsed.scheme(), "http" | "https")
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(ApiError::local(
                "invalid_origin",
                "API 地址必须使用数字形式的本机回环 IP 和 HTTP(S)，且不能包含路径或内嵌凭据。",
            ));
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|_| ApiError::local("client_init", "无法初始化 HTTP 客户端。"))?;
        Ok(Self {
            origin: origin.trim().trim_end_matches('/').to_owned(),
            client,
            credentials,
        })
    }

    pub fn execute(&self, call: ApiCall) -> Result<ApiReply, ApiError> {
        match call {
            ApiCall::Health => self.json(Method::GET, "/health", None, false),
            ApiCall::Capabilities => self.json(Method::GET, "/api/v1/capabilities", None, true),
            ApiCall::Profiles => self.json(Method::GET, "/api/v1/profiles", None, true),
            ApiCall::GalleryRecent { limit } => self.json(
                Method::GET,
                &format!("/api/v1/gallery/recent?limit={}", limit.clamp(1, 20)),
                None,
                true,
            ),
            ApiCall::GalleryPage { limit, cursor, media, query, favorite, model } => {
                let mut url = format!("/api/v1/gallery/page?limit={}", limit.clamp(1, 96));
                for (key, value) in [
                    ("cursor", cursor.as_deref()),
                    ("media", media.as_deref()),
                    ("query", query.as_deref()),
                    ("favorite", favorite.as_deref()),
                ("model", model.as_deref()),
                ] {
                    if let Some(value) = value.filter(|v| !v.is_empty()) {
                        url.push('&');
                        url.push_str(key);
                        url.push('=');
                        url.push_str(&url_encode(value));
                    }
                }
                self.json(Method::GET, &url, None, true)
            }
            ApiCall::GalleryFavorite { asset_id } => self.json(
                Method::POST,
                &format!("/api/v1/gallery/assets/{}/favorite", path_segment(&asset_id)),
                None,
                true,
            ),
            ApiCall::GalleryThumbnail { job_id, asset_id, edge } => self.gallery_thumbnail(&job_id, &asset_id, edge),
            ApiCall::GalleryZip { asset_ids, destination } => self.gallery_zip(&asset_ids, &destination),
            ApiCall::GalleryPreview { job_id, asset_id } => self.gallery_thumbnail(&job_id, &asset_id, Some(1280)),
            ApiCall::SaveLocalAsset { source, destination } => {
                std::fs::copy(&source, &destination)
                    .map(|_| ApiReply {
                        http_status: 200,
                        body: json!({"saved": true}),
                        request_id: None,
                        downloaded_asset: None,
                        thumbnail_preview: None,
                    })
                    .map_err(|error| ApiError::local("asset_save", format!("无法保存作品：{error}")))
            }
            ApiCall::SaveProfile { id, profile } => self.json(
                Method::PUT,
                &format!("/api/v1/profiles/{}", path_segment(&id)),
                Some(to_value(profile)?),
                true,
            ),
            ApiCall::SaveProfileCredential { id, credential } => {
                self.store_profile_credential(&id, credential)
            },
            ApiCall::ClearProfileCredential { id } => self.json(
                Method::DELETE,
                &format!("/api/v1/profiles/{}/credential", path_segment(&id)),
                None,
                true,
            ),
            ApiCall::GenerateImage(request) => self.json(
                Method::POST,
                "/api/v1/images/generate",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::EditImage { metadata, files } => self.edit_image(metadata, files),
            ApiCall::PromptCatalog => self.json(Method::GET, "/api/v1/prompts/catalog", None, true),
            ApiCall::PromptImport { folder } => {
                let folder_path = folder.to_string_lossy().into_owned();
                self.json(
                    Method::POST,
                    "/api/v1/prompts/import",
                    Some(json!({"folderPath": folder_path})),
                    true,
                )
            }
            ApiCall::PromptParse(request) => self.json(
                Method::POST,
                "/api/v1/prompts/parse",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::PromptCompile(request) => self.json(
                Method::POST,
                "/api/v1/prompts/compile",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::PromptExpand(request) => self.json(
                Method::POST,
                "/api/v1/prompts/expand",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::ComfyStatus => self.json(Method::GET, "/api/v1/comfyui/status", None, true),
        ApiCall::Inspiration => self.json(Method::GET, "/api/v1/agent/inspiration", None, true),
        ApiCall::DiscoverModels { base_url, provider, api_key } => self.json(
            Method::POST,
            "/api/v1/models/discover",
            Some(json!({
                "baseUrl": base_url,
                "provider": provider,
                "apiKey": api_key,
            })),
            true,
        ),
        ApiCall::CanvasDigest { session } => self.json(
            Method::GET,
            &format!("/api/v1/agent/canvas/{}/digest", path_segment(&session)),
            None,
            true,
        ),
        ApiCall::CanvasPush { session, payload } => self.json(
            Method::POST,
            &format!("/api/v1/canvas/{}/state", path_segment(&session)),
            Some(payload.clone()),
            true,
        ),
        ApiCall::DeleteAsset { job_id, asset_id } => self.json(
            Method::DELETE,
            &format!("/api/v1/jobs/{}/assets/{}", path_segment(&job_id), path_segment(&asset_id)),
            None,
            true,
        ),
        ApiCall::InspirationSearch { q, category } => {
            let mut url = String::from("/api/v1/agent/inspiration/search");
            let mut first = true;
            for (key, value) in [("q", Some(q.as_str())), ("category", category.as_deref())] {
                if let Some(value) = value.filter(|v| !v.is_empty()) {
                    url.push(if first { '?' } else { '&' });
                    first = false;
                    url.push_str(key);
                    url.push('=');
                    // 极简百分号编码：只处理会破坏查询串的字符。
                    for ch in value.chars() {
                        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
                            url.push(ch);
                        } else {
                            let mut buf = [0u8; 4];
                            for byte in ch.encode_utf8(&mut buf).bytes() {
                                url.push_str(&format!("%{byte:02X}"));
                            }
                        }
                    }
                }
            }
            self.json(Method::GET, &url, None, true)
        }
            // 服务端路由与 ApiCall 变体都已在，只是这里漏了这一臂 —— 漏了整包编译不过（E0004）。
            ApiCall::ComfyOptions => self.json(Method::GET, "/api/v1/comfyui/options", None, true),
            ApiCall::ComfyAction { action } => self.json(
                Method::POST,
                "/api/v1/comfyui/actions",
                Some(json!({"action": action})),
                true,
            ),
            ApiCall::ComfyGenerate(request) => self.json(
                Method::POST,
                "/api/v1/comfyui/generate",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::ComfyHistory { prompt_id } => self.json(
                Method::GET,
                &format!("/api/v1/comfyui/history/{}", path_segment(&prompt_id)),
                None,
                true,
            ),
            ApiCall::ComfyImport { prompt_id } => self.json(
                Method::POST,
                &format!("/api/v1/comfyui/import/{}", path_segment(&prompt_id)),
                None,
                true,
            ),
            ApiCall::CanvasGetState { session } => self.json(
                Method::GET,
                &format!("/api/v1/canvas/{}/state", path_segment(&session)),
                None,
                true,
            ),
            ApiCall::VideoProjects => self.json(Method::GET, "/api/v1/video/projects", None, true),
            ApiCall::VideoHardware => self.json(Method::GET, "/api/v1/video/hardware", None, true),
            ApiCall::VideoPresets => self.json(Method::GET, "/api/v1/video/presets", None, true),
            ApiCall::VideoCreate(request) => self.json(
                Method::POST,
                "/api/v1/video/projects",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::VideoCreateExt { name, width, height, fps } => self.json(
                Method::POST,
                "/api/v1/video/projects",
                Some(json!({ "name": name, "width": width, "height": height, "fps": fps })),
                true,
            ),
            ApiCall::VideoDeleteProject { project_id } => self.json(
                Method::DELETE,
                &format!("/api/v1/video/projects/{}", path_segment(&project_id)),
                None,
                true,
            ),
            ApiCall::VideoUpload { file } => self.upload_video(&file),
            ApiCall::VideoUploadAudio { file } => self.upload_audio(&file),
            ApiCall::VideoAddClip { project_id, media_id } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/clips", path_segment(&project_id)),
                Some(json!({"mediaId": media_id})),
                true,
            ),
            ApiCall::VideoAttachGallery {
                project_id,
                job_id,
                asset_id,
                duration_ms,
                ken_burns,
            } => self.json(
                Method::POST,
                &format!(
                    "/api/v1/video/projects/{}/clips/from-gallery",
                    path_segment(&project_id)
                ),
                Some(json!({
                    "jobId": job_id,
                    "assetId": asset_id,
                    "durationMs": duration_ms,
                    "kenBurns": ken_burns,
                })),
                true,
            ),
            ApiCall::VideoEdit { project_id, edit } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/edits", path_segment(&project_id)),
                Some(to_value(edit)?),
                true,
            ),
            ApiCall::VideoEditJson { project_id, edit } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/edits", path_segment(&project_id)),
                Some(edit),
                true,
            ),
            ApiCall::VideoUndo { project_id } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/undo", path_segment(&project_id)),
                Some(json!({})),
                true,
            ),
            ApiCall::VideoRedo { project_id } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/redo", path_segment(&project_id)),
                Some(json!({})),
                true,
            ),
            ApiCall::VideoFrame { project_id, at_ms } => self.fetch_video_frame(&project_id, at_ms),
            ApiCall::VideoSetConfig { allow_export } => self.json(
                Method::POST,
                "/api/v1/video/config",
                Some(json!({ "allowExport": allow_export })),
                true,
            ),
            ApiCall::VideoExport { project_id, format } => self.json(
                Method::POST,
                &format!(
                    "/api/v1/video/projects/{}/export",
                    path_segment(&project_id)
                ),
                Some(json!({"format": format})),
                true,
            ),
            ApiCall::VideoGenerate { payload } => self.json(
                Method::POST,
                "/api/v1/video/generate",
                Some(payload),
                true,
            ),
            ApiCall::HtmlAnimTemplates => self.json(
                Method::GET,
                "/api/v1/video/html-animation/templates",
                None,
                true,
            ),
            ApiCall::HtmlAnimRender { payload } => self.json(
                Method::POST,
                "/api/v1/video/html-animation/render",
                Some(payload),
                true,
            ),
            ApiCall::JobStatus { job_id } => self.json(
                Method::GET,
                &format!("/api/v1/jobs/{}", path_segment(&job_id)),
                None,
                true,
            ),
            ApiCall::DownloadAsset { job_id, asset_id } => self.download_asset(&job_id, &asset_id),
        }
    }

    fn send(&self, request: reqwest::blocking::RequestBuilder) -> Result<(reqwest::blocking::Response, String), ApiError> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let response = request.header("X-Request-Id", request_id.clone()).send()
            .map_err(|error| transport_error(error, &request_id))?;
        Ok((response, request_id))
    }

    fn store_profile_credential(
        &self,
        profile_id: &str,
        credential: Zeroizing<String>,
    ) -> Result<ApiReply, ApiError> {
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "尚未配置 Core 配对码。"))?;
        let mut body = Zeroizing::new(Vec::with_capacity(credential.len() + 18));
        body.extend_from_slice(b"{\"credential\":");
        serde_json::to_writer(&mut *body, credential.as_str())
            .map_err(|_| ApiError::local("credential_encode", "无法编码服务商密钥。"))?;
        body.push(b'}');
        let request = self.client.put(format!(
            "{}/api/v1/profiles/{}/credential", self.origin, path_segment(profile_id)
        ))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(token.as_str());
        let request_body = std::mem::take(&mut *body);
        drop(credential);
        let (response, request_id) = self.send(request.body(request_body))?;
        self.read_response(response, &request_id)
    }

    fn upload_video(&self, file: &PathBuf) -> Result<ApiReply, ApiError> {
        const MAX_VIDEO_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
        let metadata = std::fs::metadata(file)
            .map_err(|_| ApiError::local("input_unavailable", "无法读取所选视频文件。"))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(ApiError::local("invalid_request", "请选择非空视频文件。"));
        }
        if metadata.len() > MAX_VIDEO_UPLOAD_BYTES {
            return Err(ApiError::local("video_too_large", "视频文件超过 HTTP 上传上限（512 MiB）。"));
        }
        let file_name = file.file_name().and_then(|value| value.to_str()).unwrap_or("video").to_owned();
        let part = multipart::Part::file(file)
            .map_err(|_| ApiError::local("input_unavailable", "无法打开所选视频文件。"))?
            .file_name(file_name.clone())
            .mime_str(video_mime(&file_name))
            .map_err(|_| ApiError::local("invalid_request", "不支持此视频格式。"))?;
        let form = multipart::Form::new().part("file", part);
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "尚未配置 Core 配对码。"))?;
        let request = self.client.post(format!("{}/api/v1/video/media", self.origin))
            .bearer_auth(token.as_str())
            .multipart(form);
        let (response, request_id) = self.send(request)?;
        self.read_response(response, &request_id)
    }

    fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        authenticated: bool,
    ) -> Result<ApiReply, ApiError> {
        let mut request = self
            .client
            .request(method, format!("{}{}", self.origin, path));
        if authenticated {
            let token = self
                .credentials
                .pairing_token()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ApiError::local(
                        "credential_unconfigured",
                        "尚未在内存中配置 Core 配对码。",
                    )
                })?;
            request = request.bearer_auth(token.as_str());
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let (response, request_id) = self.send(request)?;
        self.read_response(response, &request_id)
    }

    fn download_asset(&self, job_id: &str, asset_id: &str) -> Result<ApiReply, ApiError> {
        let job_id = uuid::Uuid::parse_str(job_id)
            .map_err(|_| ApiError::local("invalid_response", "Core 返回的任务 ID 无效。"))?;
        let asset_id = uuid::Uuid::parse_str(asset_id)
            .map_err(|_| ApiError::local("invalid_response", "Core 返回的作品 ID 无效。"))?;
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local(
                    "credential_unconfigured",
                    "尚未在内存中配置 Core 配对码。",
                )
            })?;
        let request = self
            .client
            .get(format!(
                "{}/api/v1/jobs/{}/assets/{}",
                self.origin,
                path_segment(&job_id.to_string()),
                path_segment(&asset_id.to_string())
            ))
            .bearer_auth(token.as_str());
        let (response, request_id) = self.send(request)?;
        if !response.status().is_success() {
            return self.read_response(response, &request_id);
        }
        const MAX_IMAGE_ASSET_BYTES: u64 = 50 * 1024 * 1024;
        const MAX_VIDEO_ASSET_BYTES: u64 = 8 * 1024 * 1024 * 1024;
        let media_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/octet-stream")
            .split(';')
            .next()
            .unwrap_or("application/octet-stream")
            .trim()
            .to_ascii_lowercase();
        let max_bytes = if media_type.starts_with("video/") { MAX_VIDEO_ASSET_BYTES } else { MAX_IMAGE_ASSET_BYTES };
        if response.content_length().is_some_and(|size| size > max_bytes) {
            return Err(ApiError::local("asset_too_large", "Core 作品超过桌面端下载上限。"));
        }
        let extension = asset_extension(&media_type);
        let file_name = format!("{asset_id}.{extension}");
        let directory = std::env::temp_dir().join("dsh-creative-studio");
        std::fs::create_dir_all(&directory)
            .map_err(|_| ApiError::local("asset_storage", "无法创建临时作品目录。"))?;
        let temp_path = directory.join(&file_name);
        let mut output = std::fs::File::create(&temp_path)
            .map_err(|_| ApiError::local("asset_storage", "无法保存下载的作品。"))?;
        let copied = match std::io::copy(&mut response.take(max_bytes.saturating_add(1)), &mut output) {
            Ok(copied) => copied,
            Err(_) => {
                drop(output);
                let _ = std::fs::remove_file(&temp_path);
                return Err(ApiError::local("asset_download", "无法读取 Core 作品数据流。"));
            }
        };
        drop(output);
        if copied == 0 || copied > max_bytes {
            let _ = std::fs::remove_file(&temp_path);
            return Err(ApiError::local("asset_too_large", "Core 返回的作品为空或超过桌面端下载上限。"));
        }
        let bytes = media_type.starts_with("image/").then(|| std::fs::read(&temp_path).ok()).flatten();
        let preview = bytes.as_deref().and_then(|bytes| image::load_from_memory(bytes).ok()).map(|image| {
            let image = image.thumbnail(1024, 1024).to_rgba8();
            PreviewPixels {
                width: image.width() as usize,
                height: image.height() as usize,
                rgba: image.into_raw(),
            }
        });
        let is_gif = bytes.as_deref().and_then(|bytes| image::guess_format(bytes).ok()) == Some(image::ImageFormat::Gif);
        Ok(ApiReply {
            http_status: 200,
            body: json!({
                "jobId": job_id.to_string(),
                "assetId": asset_id.to_string(),
                "mediaType": media_type.clone(),
                "bytes": copied,
            }),
            request_id: Some(request_id),
            downloaded_asset: Some(DownloadedAsset {
                job_id: job_id.to_string(),
                asset_id: asset_id.to_string(),
                media_type,
                file_name,
                temp_path,
                byte_len: usize::try_from(copied).unwrap_or(usize::MAX),
                is_gif,
                preview,
            }),
            thumbnail_preview: None,
        })
    }

    /// 把一批作品打成 ZIP 存到本地。
    ///
    /// 与缩略图不同，它**不把字节留在 ApiReply 里**：ZIP 动辄几十 MB，
    /// 塞进内存再画没意义，写完就丢。回复体只带「存到哪、多少字节、跳过了几张」。
    fn gallery_zip(
        &self,
        asset_ids: &[String],
        destination: &std::path::Path,
    ) -> Result<ApiReply, ApiError> {
        // 上限与 Core 侧一致（Core 是 200 张）；这里只防「界面传了离谱的批量」。
        const MAX_ASSETS: usize = 200;
        if asset_ids.is_empty() {
            return Err(ApiError::local("empty_selection", "没有选中任何作品。"));
        }
        if asset_ids.len() > MAX_ASSETS {
            return Err(ApiError::local(
                "too_many_assets",
                format!("一次最多打包 {MAX_ASSETS} 张，当前 {} 张。", asset_ids.len()),
            ));
        }
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "尚未在内存中配置 Core 配对码。"))?;
        let url = format!("{}/api/v1/gallery/batch/zip", self.origin);
        let payload = json!({
            "assetIds": asset_ids,
            "favorite": true,
        });
        let request = self.client.post(url)
            .bearer_auth(token.as_str())
            .json(&payload);
        let (mut response, request_id) = self.send(request)?;
        if !response.status().is_success() {
            return self.read_response(response, &request_id);
        }
        // X-Skipped-Count 是 Core 用来说明「有几张没打进去」的，转发给界面。
        let skipped = response
            .headers()
            .get("x-skipped-count")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        // 落盘：先写临时文件再改名，避免中途失败留下半个 zip 让用户以为下好了。
        let staging = destination.with_extension("zip.part");
        {
            let mut file = std::fs::File::create(&staging)
                .map_err(|error| ApiError::local("zip_write", format!("无法创建下载文件：{error}")))?;
            std::io::copy(&mut response, &mut file)
                .map_err(|error| ApiError::local("zip_write", format!("下载中断：{error}")))?;
        }
        let bytes = std::fs::metadata(&staging).map(|meta| meta.len()).unwrap_or(0);
        std::fs::rename(&staging, destination)
            .map_err(|error| ApiError::local("zip_write", format!("无法保存下载文件：{error}")))?;
        Ok(ApiReply {
            http_status: 200,
            body: json!({
                // 路径直接转字符串即可；去 `\\?\` 前缀是历史包袱（Windows 长路径 API 会加），
                // 用户看到它只会困惑。
                "savedTo": destination.to_string_lossy().trim_start_matches(r"\\?\").to_string(),
                "bytes": bytes,
                "skipped": skipped,
            }),
            request_id: Some(request_id),
            downloaded_asset: None,
            thumbnail_preview: None,
        })
    }

    fn gallery_thumbnail(&self, job_id: &str, asset_id: &str, edge: Option<u32>) -> Result<ApiReply, ApiError> {
        const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;
        const MAX_THUMBNAIL_PIXELS: u64 = 8 * 1024 * 1024;
        let job_id = uuid::Uuid::parse_str(job_id)
            .map_err(|_| ApiError::local("invalid_response", "Core 返回的任务 ID 无效。"))?;
        let asset_id = uuid::Uuid::parse_str(asset_id)
            .map_err(|_| ApiError::local("invalid_response", "Core 返回的作品 ID 无效。"))?;
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "尚未在内存中配置 Core 配对码。"))?;
        let mut url = format!(
            "{}/api/v1/jobs/{}/assets/{}/thumbnail",
            self.origin, path_segment(&job_id.to_string()), path_segment(&asset_id.to_string())
        );
        if let Some(edge) = edge {
            url.push_str(&format!("?edge={edge}"));
        }
        let request = self.client.get(url)
            .bearer_auth(token.as_str());
        let (response, request_id) = self.send(request)?;
        if !response.status().is_success() {
            return self.read_response(response, &request_id);
        }
        if response.content_length().is_some_and(|size| size > MAX_THUMBNAIL_BYTES) {
            return Err(ApiError::local("thumbnail_too_large", "作品缩略图超过 4 MiB 限制。"));
        }
        let status = response.status().as_u16();
        let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0).min(MAX_THUMBNAIL_BYTES) as usize);
        response.take(MAX_THUMBNAIL_BYTES + 1).read_to_end(&mut bytes)
            .map_err(|_| ApiError::local("thumbnail_download", "无法读取作品缩略图。"))?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_THUMBNAIL_BYTES {
            return Err(ApiError::local("thumbnail_too_large", "作品缩略图为空或超过 4 MiB 限制。"));
        }
        let reader = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format()
            .map_err(|_| ApiError::local("thumbnail_decode", "作品缩略图格式不受支持。"))?;
        let (width, height) = reader.into_dimensions()
            .map_err(|_| ApiError::local("thumbnail_decode", "无法读取作品缩略图尺寸。"))?;
        if width == 0 || height == 0 || width > 4096 || height > 4096 || u64::from(width) * u64::from(height) > MAX_THUMBNAIL_PIXELS {
            return Err(ApiError::local("thumbnail_dimensions", "作品缩略图超过 800 万像素限制。"));
        }
        let image = image::load_from_memory(&bytes)
            .map_err(|_| ApiError::local("thumbnail_decode", "无法解码作品缩略图。"))?
            .thumbnail(1280, 720)
            .to_rgba8();
        let preview = PreviewPixels {
            width: image.width() as usize,
            height: image.height() as usize,
            rgba: image.into_raw(),
        };
        Ok(ApiReply {
            http_status: status,
            body: json!({"thumbnailReady": true}),
            request_id: Some(request_id),
            downloaded_asset: None,
            thumbnail_preview: Some(preview),
        })
    }

    fn upload_audio(&self, path: &std::path::Path) -> Result<ApiReply, ApiError> {
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local("credential_unconfigured", "尚未在内存中配置 Core 配对码。")
            })?;
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("audio.mp3")
            .to_owned();
        let bytes = std::fs::read(path)
            .map_err(|_| ApiError::local("input_unavailable", format!("无法读取所选音频：{name}")))?;
        let part = multipart::Part::bytes(bytes)
            .file_name(name)
            .mime_str("application/octet-stream")
            .map_err(|_| ApiError::local("invalid_request", "音频表单构造失败。"))?;
        let form = multipart::Form::new().part("file", part);
        let request = self
            .client
            .post(format!("{}/api/v1/video/audio", self.origin))
            .bearer_auth(token.as_str())
            .multipart(form);
        let (response, request_id) = self.send(request)?;
        self.read_response(response, &request_id)
    }

    fn fetch_video_frame(&self, project_id: &str, at_ms: u64) -> Result<ApiReply, ApiError> {
        const MAX_FRAME_BYTES: u64 = 4 * 1024 * 1024;
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local("credential_unconfigured", "尚未在内存中配置 Core 配对码。")
            })?;
        let url = format!(
            "{}/api/v1/video/projects/{}/frame?atMs={at_ms}&edge=720",
            self.origin,
            path_segment(project_id)
        );
        let request = self.client.get(url).bearer_auth(token.as_str());
        let (response, request_id) = self.send(request)?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return self.read_response(response, &request_id);
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_FRAME_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| ApiError::local("frame_download", "无法读取视频预览帧。"))?;
        let image = image::load_from_memory(&bytes)
            .map_err(|_| ApiError::local("invalid_frame", "视频预览帧解码失败。"))?;
        let rgba = image.thumbnail(960, 540).to_rgba8();
        let preview = PreviewPixels {
            width: rgba.width() as usize,
            height: rgba.height() as usize,
            rgba: rgba.into_raw(),
        };
        Ok(ApiReply {
            http_status: status,
            body: json!({ "frameReady": true, "atMs": at_ms }),
            request_id: Some(request_id),
            downloaded_asset: None,
            thumbnail_preview: Some(preview),
        })
    }

    fn edit_image(
        &self,
        metadata: ImageEditMetadata,
        files: Vec<PathBuf>,
    ) -> Result<ApiReply, ApiError> {
        if files.is_empty() {
            return Err(ApiError::local(
                "invalid_request",
                "请至少选择一张参考图。",
            ));
        }
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local(
                    "credential_unconfigured",
                    "尚未在内存中配置 Core 配对码。",
                )
            })?;
        let metadata = serde_json::to_string(&metadata).map_err(|_| {
            ApiError::local("invalid_request", "无法编码图片编辑参数。")
        })?;
        let mut form = multipart::Form::new().text("metadata", metadata);
        for path in files {
            let name = path
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or("reference-image")
                .to_owned();
            let bytes = std::fs::read(&path).map_err(|_| {
                ApiError::local(
                    "input_unavailable",
                    format!("无法读取所选图片：{name}"),
                )
            })?;
            let mime = image_mime(&name);
            let part = multipart::Part::bytes(bytes)
                .file_name(name)
                .mime_str(mime)
                .map_err(|_| ApiError::local("invalid_request", "不支持此图片格式。"))?;
            form = form.part("images", part);
        }
        let request = self
            .client
            .post(format!("{}/api/v1/images/edit", self.origin))
            .bearer_auth(token.as_str())
            .multipart(form);
        let (response, request_id) = self.send(request)?;
        self.read_response(response, &request_id)
    }

    fn read_response(&self, response: reqwest::blocking::Response, request_id: &str) -> Result<ApiReply, ApiError> {
        let response_request_id = response.headers().get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .filter(|value| !value.is_empty())
            .unwrap_or(request_id)
            .to_owned();
        let status = response.status().as_u16();
        let body: Value = response.json().map_err(|_| {
            ApiError::local(
                "invalid_response",
                format!("Core 返回了非 JSON 响应（HTTP {status}）。"),
            ).with_request_id(&response_request_id)
        })?;
        Ok(ApiReply {
            http_status: status,
            body,
            request_id: Some(response_request_id),
            downloaded_asset: None,
            thumbnail_preview: None,
        })
    }
}

fn to_value<T: Serialize>(value: T) -> Result<Value, ApiError> {
    serde_json::to_value(value)
        .map_err(|_| ApiError::local("invalid_request", "无法编码请求参数。"))
}

fn transport_error(error: reqwest::Error, request_id: &str) -> ApiError {
    let message = if error.is_timeout() {
        "Core 请求超时。"
    } else if error.is_connect() {
        "无法连接到 Core，服务可能尚未启动或连接被拒绝。"
    } else {
        "Core 在返回响应前发生网络错误。"
    };
    ApiError::local("service_unavailable", message).with_request_id(request_id)
}

fn asset_extension(media_type: &str) -> &'static str {
    match media_type {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => "bin",
    }
}

fn video_mime(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "m4v" => "video/x-m4v",
        _ => "application/octet-stream",
    }
}

fn image_mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "image/jpeg",
    }
}

/// 查询参数编码：只保留 RFC 3986 的 unreserved 集合，其余按 UTF-8 逐字节转义。
///
/// 不能直接拼原文：搜索关键词允许中文与空格，未编码会被服务端按错误的分隔规则切开。
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn path_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn response_data(reply: &ApiReply) -> &Value {
    reply.body.get("data").unwrap_or(&reply.body)
}

pub fn decode_data<T: DeserializeOwned>(reply: &ApiReply) -> Option<T> {
    serde_json::from_value(response_data(reply).clone()).ok()
}

pub fn decode_job_receipt(reply: &ApiReply) -> Option<JobReceipt> {
    let receipt: JobReceipt = serde_json::from_value(response_data(reply).clone()).ok()?;
    (!receipt.job_id.is_empty()).then_some(receipt)
}
