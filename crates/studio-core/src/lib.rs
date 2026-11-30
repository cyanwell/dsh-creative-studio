pub mod comfy_service;
pub mod danfang;
pub mod gallery_service;
pub mod image_adapters;
pub mod prompt_service;
pub mod video_service;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use image::AnimationDecoder;
use keyring::{Entry, Error as KeyringError};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use studio_api::{
    ApiError, ApiErrorCode, ArtifactRef, CapabilitiesResponse, CapabilityStatus, CompatEditFormat,
    HealthResponse, ImageEditRequest, ImageGenerateRequest, ImageInput, JobReceipt, JobState,
    ModelCapability, OutputFormat, ProfileSummary, ProfileUpsertRequest, PromptCatalogStatus,
    Provider,
};
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

const KEYRING_SERVICE: &str = "dsh-creative-studio";
const API_TOKEN_USER: &str = "core-api-token";
const ADMIN_TOKEN_USER: &str = "core-admin-token";
const PROVIDER_KEYRING_SERVICE: &str = "dsh-creative-studio-provider";
const MAX_PROFILE_ID_BYTES: usize = 128;
const MAX_PROVIDER_CREDENTIAL_BYTES: usize = 4096;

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

pub struct StudioCore {
    data_dir: PathBuf,
    db: Mutex<Connection>,
    thumbnail_lock: Mutex<()>,
    api_token: String,
    admin_token: String,
    provider_credential_override: Option<Mutex<Option<String>>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "request", rename_all = "snake_case")]
enum ImageJobPayload {
    Generate(ImageGenerateRequest),
    Edit(ImageEditRequest),
}

/// 一次图像请求要用到的全部 provider 侧状态。provider 决定打哪个适配器 ——
/// 不在这里带上它，分派处就得再查一次库，两边判断还可能不一致。
struct ImageProviderContext {
    provider: Provider,
    model: String,
    base_url: reqwest::Url,
    capability: ModelCapability,
    api_key: String,
}

/// 生成/编辑成功的统一返回：字节 + MIME + 宽高。
pub(crate) type GeneratedImage = (Vec<u8>, String, u32, u32);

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
            "PRAGMA journal_mode=WAL;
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
             );",
        )?;
        Ok(Self {
            data_dir,
            db: Mutex::new(conn),
            thumbnail_lock: Mutex::new(()),
            api_token,
            admin_token,
            provider_credential_override: _test_provider_credential
                .map(|credential| Mutex::new(Some(credential))),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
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
        }
    }

    pub fn profiles(&self) -> Result<Vec<ProfileSummary>, CoreError> {
        let db = self
            .db
            .lock()
            .map_err(|_| CoreError::InvalidProfile("profile store lock poisoned".into()))?;
        let mut stmt = db.prepare("SELECT id, label, provider, base_url, model, text_model, models_json FROM profiles ORDER BY label, id")?;
        let rows = stmt.query_map([], |row| {
            let models_json: String = row.get(6)?;
            let models: BTreeMap<String, ModelCapability> = serde_json::from_str(&models_json)
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        6,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                models,
            ))
        })?;
        let mut profiles = Vec::new();
        for row in rows {
            let (id, label, provider, base_url, model, text_model, models) = row?;
            let credential_configured = self.provider_credential_configured(&id);
            profiles.push(ProfileSummary {
                id,
                label,
                provider,
                base_url,
                model,
                text_model,
                models,
                credential_configured,
            });
        }
        Ok(profiles)
    }

    pub fn upsert_profile(
        &self,
        id: &str,
        profile: ProfileUpsertRequest,
    ) -> Result<ProfileSummary, CoreError> {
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
        Ok(ProfileSummary {
            id: id.to_owned(),
            label: profile.label,
            provider: profile.provider,
            base_url: profile.base_url,
            model: profile.model,
            text_model: profile.text_model,
            models: profile.models,
            credential_configured,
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
        self.enqueue_payload(request_id, &ImageJobPayload::Generate(request.clone()))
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
        let artifact = self.write_image_asset(job_id, &bytes, &media_type, width, height)?;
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
        };
        let mut generated: Vec<(Vec<u8>, String, u32, u32)> = Vec::with_capacity(count as usize);
        let mut failure: Option<ApiError> = None;
        for index in 0..count {
            let attempt = match &payload {
                ImageJobPayload::Generate(request) => self.generate_image_once(request).await,
                ImageJobPayload::Edit(request) => self.edit_image_once(request).await,
            };
            match attempt {
                Ok(image) => generated.push(image),
                Err(error) => {
                    // 已经有成功的就保留，没有就把错误交给下面统一处理
                    failure = Some(error);
                    break;
                }
            }
            if count > 1 {
                // 进度按张数推进，界面能看到「2/3」这种中间态
                receipt.progress_percent = Some(5 + (90 * (index + 1)) / count);
                receipt.updated_at = Utc::now().to_rfc3339();
                let _ = self.save_job(&receipt);
            }
        }
        let generated = match failure {
            Some(error) if generated.is_empty() => Err(error),
            _ => Ok(generated),
        };
        match generated {
            Ok(images) => {
                let mut stored = Vec::with_capacity(images.len());
                let mut store_failed = false;
                for (bytes, media_type, width, height) in &images {
                    match self.write_image_asset(job_id, bytes, media_type, *width, *height) {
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

    fn write_image_asset(
        &self,
        job_id: Uuid,
        bytes: &[u8],
        media_type: &str,
        width: u32,
        height: u32,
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
        Ok(ArtifactRef {
            asset_id: asset_id.to_string(),
            media_type: media_type.to_owned(),
            bytes: bytes.len() as u64,
            width: Some(width),
            height: Some(height),
        })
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
                serde_json::to_string(&receipt.state)?,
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
        let context =
            self.image_provider_context(&request.profile_id, request.model.as_deref(), false)?;
        if context.provider.uses_openai_images() {
            return self.generate_openai_image_with(request, &context).await;
        }
        image_adapters::generate(context.provider, request, &context).await
    }

    async fn generate_openai_image(
        &self,
        request: &ImageGenerateRequest,
    ) -> Result<GeneratedImage, ApiError> {
        if request.prompt.trim().is_empty() {
            return Err(ApiError::invalid("prompt must not be empty"));
        }
        let context =
            self.image_provider_context(&request.profile_id, request.model.as_deref(), false)?;
        self.generate_openai_image_with(request, &context).await
    }

    async fn generate_openai_image_with(
        &self,
        request: &ImageGenerateRequest,
        context: &ImageProviderContext,
    ) -> Result<GeneratedImage, ApiError> {
        validate_model_size(&context.capability, &context.model, &request.size)?;
        if let Some(format) = request.output_format {
            validate_output_format(&context.capability, format)?;
        }
        if let Some(quality) = request
            .quality
            .as_deref()
            .filter(|quality| !quality.trim().is_empty() && *quality != "__default__")
        {
            if !context.capability.qualities.is_empty()
                && !context
                    .capability
                    .qualities
                    .iter()
                    .any(|value| value == quality)
            {
                return Err(ApiError {
                    code: ApiErrorCode::UnsupportedCapability,
                    message: "Selected quality is not allowed for this model".into(),
                    retryable: false,
                });
            }
        }
        let gif = studio_api::validate_gif_options(request, false)?;
        if gif.is_some() && !context.capability.gif_support {
            return Err(ApiError {
                code: ApiErrorCode::UnsupportedCapability,
                message: "Selected model does not support GIF output".into(),
                retryable: false,
            });
        }
        let mut body =
            json!({"model": context.model, "prompt": request.prompt, "size": request.size});
        if let Some(quality) = request
            .quality
            .as_deref()
            .filter(|quality| !quality.trim().is_empty() && *quality != "__default__")
        {
            body["quality"] = json!(quality);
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
        let client = image_http_client()?;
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

    /// 编辑请求的分派入口，与 generate_image_once 对称。
    async fn edit_image_once(
        &self,
        request: &ImageEditRequest,
    ) -> Result<GeneratedImage, ApiError> {
        Self::validate_edit_inputs(request)?;
        let metadata = &request.metadata;
        let context =
            self.image_provider_context(&metadata.profile_id, metadata.model.as_deref(), true)?;
        if context.provider.uses_openai_images() {
            return self.edit_openai_image_with(request, &context).await;
        }
        image_adapters::edit(context.provider, request, &context).await
    }

    async fn edit_openai_image(
        &self,
        request: &ImageEditRequest,
    ) -> Result<GeneratedImage, ApiError> {
        Self::validate_edit_inputs(request)?;
        let metadata = &request.metadata;
        let context =
            self.image_provider_context(&metadata.profile_id, metadata.model.as_deref(), true)?;
        self.edit_openai_image_with(request, &context).await
    }

    /// 编辑请求的公共校验：这些规则与 provider 无关（不带 GIF、参考图个数与体积），
    /// 抽出来是为了让五家适配器共用同一套，而不是每家各写一份、某家漏一条。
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
        if request.images.is_empty() || request.images.len() > 16 {
            return Err(ApiError::invalid(
                "image edit requires between 1 and 16 input images",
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
        if let Some(quality) = metadata
            .quality
            .as_deref()
            .filter(|quality| !quality.trim().is_empty() && *quality != "__default__")
        {
            if !context.capability.qualities.is_empty()
                && !context
                    .capability
                    .qualities
                    .iter()
                    .any(|value| value == quality)
            {
                return Err(ApiError {
                    code: ApiErrorCode::UnsupportedCapability,
                    message: "Selected quality is not allowed for this model".into(),
                    retryable: false,
                });
            }
        }
        let mut extras = json!({});
        merge_extra_body(
            &mut extras,
            context.capability.extra_body.as_ref(),
            metadata.extra_body.as_ref(),
        )?;
        // Adapted from dsh-image-gen 0.8.5 lib/index.js (generateOpenAICompatibleImage/editOpenAICompatibleImage; Apache-2.0, Copyright (c) 2026 shanliuling); this Rust request encoder is modified for Studio.
        let endpoint = provider_endpoint(&context.base_url, "edits");
        let client = image_http_client()?;
        let response = match context.capability.edit_format.unwrap_or(CompatEditFormat::Multipart) {
            CompatEditFormat::JsonImageUrlArray => {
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
                if let Some(quality) = metadata.quality.as_deref().filter(|quality| !quality.trim().is_empty() && *quality != "__default__") {
                    body["quality"] = json!(quality);
                }
                merge_extra_body(&mut body, Some(&extras), None)?;
                client.post(endpoint).bearer_auth(&context.api_key).json(&body).send().await.map_err(|_| provider_unreachable())?
            }
            CompatEditFormat::FormReferenceImages => {
                let mut form = reqwest::multipart::Form::new()
                    .text("model", context.model.clone())
                    .text("prompt", metadata.prompt.clone());
                if let Some(size) = metadata.size.as_deref().filter(|size| !size.is_empty()) {
                    form = form.text("size", size.to_owned());
                }
                if let Some(quality) = metadata.quality.as_deref().filter(|quality| !quality.trim().is_empty() && *quality != "__default__") {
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
            CompatEditFormat::Multipart => {
                let mut form = reqwest::multipart::Form::new()
                    .text("model", context.model.clone())
                    .text("prompt", metadata.prompt.clone());
                if let Some(size) = &metadata.size {
                    form = form.text("size", size.clone());
                }
                if let Some(quality) = metadata.quality.as_deref().filter(|quality| !quality.trim().is_empty() && *quality != "__default__") {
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
        let provider = Provider::from_slug(&provider).ok_or_else(|| ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: format!(
                "Unsupported profile provider. This build supports: {}",
                Provider::ALL
                    .iter()
                    .map(|provider| provider.slug())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            retryable: false,
        })?;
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
        let capability = models.get(&model).cloned().ok_or_else(|| ApiError {
            code: ApiErrorCode::UnsupportedCapability,
            message: "Selected model is not present in the profile capability table".into(),
            retryable: false,
        })?;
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
        Ok(ImageProviderContext {
            provider,
            model,
            base_url,
            capability,
            api_key,
        })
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

fn image_http_client() -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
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
    validate_size(capability, size)?;
    if model.to_ascii_lowercase().starts_with("gpt-image-2") {
        if studio_api::parse_dimensions(size).is_err()
            && capability.sizes.iter().any(|choice| choice == size)
        {
            return Ok(());
        }
        studio_api::validate_gpt_image_2_size(size)?;
    }
    Ok(())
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
    if size == "auto" && capability.sizes.is_empty() && capability.size_table.is_empty() {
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

async fn read_provider_image(
    response: reqwest::Response,
    client: &reqwest::Client,
    provider_origin: &reqwest::Url,
    expected_format: Option<OutputFormat>,
    expected_gif_frames: Option<u8>,
) -> Result<GeneratedImage, ApiError> {
    read_provider_image_with(
        response,
        client,
        provider_origin,
        expected_format,
        expected_gif_frames,
        false,
    )
    .await
}

/// `allow_cross_origin`：DashScope / xAI / Seedream / 智谱把成品图放在自己的对象存储域名上，
/// 与 API 域名不同源 —— 只认同源会把「图其实已经生成好了」判成失败。
/// 放开的是「哪个域」，没放开「能不能指向内网、能不能带凭据」，这两条仍在下面守着。
async fn read_provider_image_with(
    response: reqwest::Response,
    client: &reqwest::Client,
    provider_origin: &reqwest::Url,
    expected_format: Option<OutputFormat>,
    expected_gif_frames: Option<u8>,
    allow_cross_origin: bool,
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
    let bytes = if let Some(encoded) = item.get("b64_json").and_then(Value::as_str) {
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
        // 跨源只对声明了 allow_cross_origin 的适配器开，且目标仍须是 HTTPS 或回环地址 ——
        // 否则一条被篡改的响应就能把服务端当跳板去拉内网。
        let same_origin = url.origin() == provider_origin.origin();
        let cross_origin_allowed = allow_cross_origin && provider_url_may_receive_key(&url);
        if (!same_origin && !cross_origin_allowed)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message:
                    "Provider image URL must be same-origin and contain no credentials or fragment"
                        .into(),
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
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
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
        let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes.as_slice()))
            .map_err(|_| ApiError {
            code: ApiErrorCode::UpstreamError,
            message: "Provider GIF could not be decoded".into(),
            retryable: false,
        })?;
        let limit = expected_gif_frames.map(usize::from).unwrap_or(256);
        let mut actual = 0usize;
        for frame in decoder.into_frames() {
            frame.map_err(|_| ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider GIF frame could not be decoded".into(),
                retryable: false,
            })?;
            actual += 1;
            if actual > limit {
                return Err(ApiError {
                    code: ApiErrorCode::UpstreamError,
                    message: "Provider GIF frame count exceeded the requested limit".into(),
                    retryable: false,
                });
            }
        }
        if actual < 2 || expected_gif_frames.is_some_and(|expected| actual != usize::from(expected))
        {
            return Err(ApiError {
                code: ApiErrorCode::UpstreamError,
                message: "Provider GIF frame count did not match the requested multi-frame output"
                    .into(),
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
    if let Some(path) = std::env::var_os("CREATIVE_STUDIO_HOME") {
        return Ok(PathBuf::from(path));
    }
    let local = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("XDG_DATA_HOME"));
    local
        .map(PathBuf::from)
        .map(|p| p.join("dsh-creative-studio"))
        .ok_or(CoreError::MissingDataDirectory)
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

fn validate_profile(id: &str, profile: &ProfileUpsertRequest) -> Result<(), CoreError> {
    validate_profile_id(id)?;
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
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host.to_ascii_lowercase().ends_with(".localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::JoinHandle;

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
        assert_eq!(body["size"], "3:2");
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
        let (base_url, server) = spawn_provider(429, b"{}".to_vec());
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
        assert!(text.contains("name=\"image[]\""));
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
            core.edit_openai_image(&gif_edit).await.unwrap_err().code,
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
        assert!(core.generate_openai_image(&gif_request).await.is_err());
        let _ = server.join().unwrap();
        drop(core);

        let body = json!({"data": [{"url": "https://elsewhere.invalid/image.png"}]})
            .to_string()
            .into_bytes();
        let (base_url, server) = spawn_provider(200, body);
        let (other_core, other_dir) = open_mock_core(base_url);
        let request_id = Uuid::new_v4();
        let request = request(request_id, Some(OutputFormat::Png), None);
        assert!(
            other_core
                .generate_openai_image(&request)
                .await
                .unwrap_err()
                .message
                .contains("same-origin")
        );
        let _ = server.join().unwrap();
        drop(other_core);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other_dir).unwrap();
    }
}
