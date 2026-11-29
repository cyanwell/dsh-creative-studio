use reqwest::{Method, Url, blocking::{Client, multipart}};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{io::Read, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use zeroize::Zeroizing;

pub const DEFAULT_ORIGIN: &str = "http://127.0.0.1:47321";

pub trait CredentialProvider: Send + Sync {
    fn pairing_token(&self) -> Option<zeroize::Zeroizing<String>>;
}

#[derive(Clone, Debug)]
pub struct ApiReply {
    pub http_status: u16,
    pub body: Value,
    pub downloaded_asset: Option<DownloadedAsset>,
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

#[derive(Clone, Debug)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

impl ApiError {
    fn local(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
        }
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

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyGenerateRequest {
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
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
    ComfyHistory { prompt_id: String },
    VideoProjects,
    VideoCreate(VideoProjectCreateRequest),
    VideoUpload { file: PathBuf },
    VideoAddClip { project_id: String, media_id: String },
    VideoEdit {
        project_id: String,
        edit: VideoEdit,
    },
    VideoExport {
        project_id: String,
        format: String,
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
            .map_err(|_| ApiError::local("invalid_origin", "Enter a valid API origin."))?;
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
                "The API origin must use a numeric loopback IP over HTTP(S), without a path or embedded credentials.",
            ));
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|_| ApiError::local("client_init", "Could not initialize the HTTP client."))?;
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
            ApiCall::VideoProjects => self.json(Method::GET, "/api/v1/video/projects", None, true),
            ApiCall::VideoCreate(request) => self.json(
                Method::POST,
                "/api/v1/video/projects",
                Some(to_value(request)?),
                true,
            ),
            ApiCall::VideoUpload { file } => self.upload_video(&file),
            ApiCall::VideoAddClip { project_id, media_id } => self.json(
                Method::POST,
                &format!("/api/v1/video/projects/{}/clips", path_segment(&project_id)),
                Some(json!({"mediaId": media_id})),
                true,
            ),
            ApiCall::VideoEdit { project_id, edit } => self.json(
                Method::PATCH,
                &format!("/api/v1/video/projects/{}", path_segment(&project_id)),
                Some(to_value(edit)?),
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
            ApiCall::JobStatus { job_id } => self.json(
                Method::GET,
                &format!("/api/v1/jobs/{}", path_segment(&job_id)),
                None,
                true,
            ),
            ApiCall::DownloadAsset { job_id, asset_id } => self.download_asset(&job_id, &asset_id),
        }
    }

    fn store_profile_credential(
        &self,
        profile_id: &str,
        credential: Zeroizing<String>,
    ) -> Result<ApiReply, ApiError> {
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "Pairing token is not configured."))?;
        let mut body = Zeroizing::new(Vec::with_capacity(credential.len() + 18));
        body.extend_from_slice(b"{\"credential\":");
        serde_json::to_writer(&mut *body, credential.as_str())
            .map_err(|_| ApiError::local("credential_encode", "Could not encode the provider credential."))?;
        body.push(b'}');
        let request = self.client.put(format!(
            "{}/api/v1/profiles/{}/credential", self.origin, path_segment(profile_id)
        ))
            .header("X-Request-Id", uuid::Uuid::new_v4().to_string())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .bearer_auth(token.as_str());
        let request_body = std::mem::take(&mut *body);
        drop(credential);
        let response = request.body(request_body).send().map_err(transport_error)?;
        self.read_response(response)
    }

    fn upload_video(&self, file: &PathBuf) -> Result<ApiReply, ApiError> {
        const MAX_VIDEO_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
        let metadata = std::fs::metadata(file)
            .map_err(|_| ApiError::local("input_unavailable", "Could not read the selected video file."))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(ApiError::local("invalid_request", "Select a non-empty video file."));
        }
        if metadata.len() > MAX_VIDEO_UPLOAD_BYTES {
            return Err(ApiError::local("video_too_large", "Video file exceeds the 512 MiB HTTP limit."));
        }
        let file_name = file.file_name().and_then(|value| value.to_str()).unwrap_or("video").to_owned();
        let part = multipart::Part::file(file)
            .map_err(|_| ApiError::local("input_unavailable", "Could not open the selected video file."))?
            .file_name(file_name.clone())
            .mime_str(video_mime(&file_name))
            .map_err(|_| ApiError::local("invalid_request", "Unsupported video media type."))?;
        let form = multipart::Form::new().part("file", part);
        let token = self.credentials.pairing_token().filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ApiError::local("credential_unconfigured", "Pairing token is not configured."))?;
        let response = self.client.post(format!("{}/api/v1/video/media", self.origin))
            .header("X-Request-Id", uuid::Uuid::new_v4().to_string())
            .bearer_auth(token.as_str())
            .multipart(form)
            .send()
            .map_err(transport_error)?;
        self.read_response(response)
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
            .request(method, format!("{}{}", self.origin, path))
            .header("X-Request-Id", uuid::Uuid::new_v4().to_string());
        if authenticated {
            let token = self
                .credentials
                .pairing_token()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    ApiError::local(
                        "credential_unconfigured",
                        "Pairing token is not configured in memory.",
                    )
                })?;
            request = request.bearer_auth(token.as_str());
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        self.read_response(request.send().map_err(transport_error)?)
    }

    fn download_asset(&self, job_id: &str, asset_id: &str) -> Result<ApiReply, ApiError> {
        let job_id = uuid::Uuid::parse_str(job_id)
            .map_err(|_| ApiError::local("invalid_response", "Core returned an invalid job id."))?;
        let asset_id = uuid::Uuid::parse_str(asset_id)
            .map_err(|_| ApiError::local("invalid_response", "Core returned an invalid asset id."))?;
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local(
                    "credential_unconfigured",
                    "Pairing token is not configured in memory.",
                )
            })?;
        let response = self
            .client
            .get(format!(
                "{}/api/v1/jobs/{}/assets/{}",
                self.origin,
                path_segment(&job_id.to_string()),
                path_segment(&asset_id.to_string())
            ))
            .header("X-Request-Id", uuid::Uuid::new_v4().to_string())
            .bearer_auth(token.as_str())
            .send()
            .map_err(transport_error)?;
        if !response.status().is_success() {
            return self.read_response(response);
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
            return Err(ApiError::local("asset_too_large", "Core asset exceeds the desktop download limit."));
        }
        let extension = asset_extension(&media_type);
        let file_name = format!("{asset_id}.{extension}");
        let directory = std::env::temp_dir().join("dsh-creative-studio");
        std::fs::create_dir_all(&directory)
            .map_err(|_| ApiError::local("asset_storage", "Could not create the temporary asset directory."))?;
        let temp_path = directory.join(&file_name);
        let mut output = std::fs::File::create(&temp_path)
            .map_err(|_| ApiError::local("asset_storage", "Could not store the downloaded asset."))?;
        let copied = match std::io::copy(&mut response.take(max_bytes.saturating_add(1)), &mut output) {
            Ok(copied) => copied,
            Err(_) => {
                drop(output);
                let _ = std::fs::remove_file(&temp_path);
                return Err(ApiError::local("asset_download", "Could not read the Core asset stream."));
            }
        };
        drop(output);
        if copied == 0 || copied > max_bytes {
            let _ = std::fs::remove_file(&temp_path);
            return Err(ApiError::local("asset_too_large", "Core returned an empty asset or exceeded the desktop download limit."));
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
                "Select at least one reference image.",
            ));
        }
        let token = self
            .credentials
            .pairing_token()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                ApiError::local(
                    "credential_unconfigured",
                    "Pairing token is not configured in memory.",
                )
            })?;
        let metadata = serde_json::to_string(&metadata).map_err(|_| {
            ApiError::local("invalid_request", "Could not encode image edit metadata.")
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
                    format!("Could not read selected image: {name}"),
                )
            })?;
            let mime = image_mime(&name);
            let part = multipart::Part::bytes(bytes)
                .file_name(name)
                .mime_str(mime)
                .map_err(|_| ApiError::local("invalid_request", "Unsupported image media type."))?;
            form = form.part("images", part);
        }
        let request = self
            .client
            .post(format!("{}/api/v1/images/edit", self.origin))
            .header("X-Request-Id", uuid::Uuid::new_v4().to_string())
            .bearer_auth(token.as_str())
            .multipart(form);
        self.read_response(request.send().map_err(transport_error)?)
    }

    fn read_response(&self, response: reqwest::blocking::Response) -> Result<ApiReply, ApiError> {
        let status = response.status().as_u16();
        let body: Value = response.json().map_err(|_| {
            ApiError::local(
                "invalid_response",
                format!("Core returned a non-JSON response (HTTP {status})."),
            )
        })?;
        Ok(ApiReply {
            http_status: status,
            body,
            downloaded_asset: None,
        })
    }
}

fn to_value<T: Serialize>(value: T) -> Result<Value, ApiError> {
    serde_json::to_value(value)
        .map_err(|_| ApiError::local("invalid_request", "Could not encode the typed request."))
}

fn transport_error(error: reqwest::Error) -> ApiError {
    let message = if error.is_timeout() {
        "Core request timed out."
    } else if error.is_connect() {
        "Core is offline or refused the connection."
    } else {
        "Core request failed before a response was received."
    };
    ApiError::local("service_unavailable", message)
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
