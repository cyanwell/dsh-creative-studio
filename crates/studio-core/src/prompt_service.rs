use super::{CoreError, StudioCore};
use chrono::Utc;
use prompt_workbench::{
    Catalog, CharacterAppearance, ImportError, PromptCatalogEntry, PromptDraft, PromptStyleEntry,
    compile_prompt_with_negative, import_catalog_dir,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;
use studio_api::{
    PromptCatalogImportResult, PromptCatalogStatus, PromptExpandRequest, PromptOutputItem,
    PromptOutputsResponse, PromptTextRequest,
};
use thiserror::Error;

const SNAPSHOT_KEY: &str = "prompt_catalog_snapshot_v1";
const META_KEY: &str = "prompt_catalog_meta";
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROMPT_TEXT_BYTES: usize = 64 * 1024;
const MAX_DRAFT_TAGS: usize = 512;
const MAX_DRAFT_CHARACTERS: usize = 64;
const MAX_PROVIDER_BASE_URL_BYTES: usize = 2048;
const MAX_PROVIDER_CREDENTIAL_BYTES: usize = 4096;
const MAX_PROVIDER_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_EXPANDED_PROMPT_BYTES: usize = 64 * 1024;
const PROMPT_PROVIDER_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Error)]
pub enum PromptServiceError {
    #[error("Prompt catalogue import failed: {0}")]
    Import(#[from] ImportError),
    #[error("Invalid prompt request: {0}")]
    InvalidRequest(String),
    #[error("Prompt catalogue is not imported")]
    CatalogUnavailable,
    #[error("Prompt catalogue snapshot is invalid")]
    CorruptSnapshot,
    #[error("Prompt store is unavailable")]
    StoreUnavailable,
    #[error("Prompt profile was not found")]
    ProfileNotFound,
    #[error("Prompt expansion requires an OpenAI-compatible profile")]
    UnsupportedProfile,
    #[error("Prompt expansion textModel is not configured")]
    TextModelUnavailable,
    #[error("Prompt provider credential is unavailable")]
    CredentialUnavailable,
    #[error("Prompt provider endpoint is invalid")]
    InvalidProviderEndpoint,
    #[error("Prompt provider could not be reached")]
    ProviderUnavailable,
    #[error("Prompt provider rate limit was reached")]
    ProviderRateLimited,
    #[error("Prompt provider returned HTTP {0}")]
    ProviderHttpStatus(u16),
    #[error("Prompt provider response exceeded the configured byte limit")]
    ProviderResponseTooLarge,
    #[error("Prompt provider returned an invalid response")]
    ProviderResponseInvalid,
    #[error(transparent)]
    Storage(#[from] rusqlite::Error),
    #[error(transparent)]
    Core(#[from] CoreError),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptCatalogSnapshot {
    version: u8,
    entries: Vec<PromptCatalogEntry>,
    styles: Vec<PromptStyleEntry>,
}

#[derive(Debug, Clone)]
pub struct PromptExpansionPlan {
    pub profile_id: String,
    pub provider: String,
    pub base_url: String,
    pub text_model: String,
    pub prompt: String,
    pub nsfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptExpansionResult {
    pub expanded_prompt: String,
    pub text_model: String,
}

impl StudioCore {
    /// Imports and validates the user-selected local catalogue before replacing only its two settings rows.
    pub fn import_prompt_catalog(
        &self,
        folder: impl AsRef<Path>,
    ) -> Result<PromptCatalogImportResult, PromptServiceError> {
        let folder = folder.as_ref();
        if folder.as_os_str().is_empty() {
            return Err(PromptServiceError::InvalidRequest(
                "folderPath must name a local catalogue directory".into(),
            ));
        }

        let catalog = normalize_catalog(import_catalog_dir(folder)?)?;
        let snapshot = PromptCatalogSnapshot {
            version: 1,
            entries: catalog.entries().to_vec(),
            styles: catalog.styles().to_vec(),
        };
        let snapshot_json = serde_json::to_string(&snapshot).map_err(CoreError::from)?;
        if snapshot_json.len() > MAX_SNAPSHOT_BYTES {
            return Err(PromptServiceError::InvalidRequest(
                "Normalized prompt catalogue exceeds the 8 MiB storage limit".into(),
            ));
        }

        let counts = catalog.counts();
        let imported_at = Utc::now().to_rfc3339();
        let source_label = "Local prompt catalogue".to_owned();
        let metadata = PromptCatalogStatus {
            imported: true,
            tags: counts.tags as u64,
            characters: counts.characters as u64,
            styles: counts.styles as u64,
            source_label: Some(source_label.clone()),
            imported_at: Some(imported_at.clone()),
        };
        let metadata_json = serde_json::to_string(&metadata).map_err(CoreError::from)?;

        let mut db = self
            .db
            .lock()
            .map_err(|_| PromptServiceError::StoreUnavailable)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![SNAPSHOT_KEY, snapshot_json],
        )?;
        tx.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![META_KEY, metadata_json],
        )?;
        tx.commit()?;

        Ok(PromptCatalogImportResult {
            tags: metadata.tags,
            characters: metadata.characters,
            styles: metadata.styles,
            source_label,
            imported_at,
        })
    }

    /// Missing snapshot is represented as unknown/null, not as an invented empty catalogue.
    pub fn prompt_catalog_state(&self) -> Result<Option<PromptCatalogStatus>, PromptServiceError> {
        let db = self
            .db
            .lock()
            .map_err(|_| PromptServiceError::StoreUnavailable)?;
        let Some(catalog) = read_catalog_snapshot(&db)? else {
            return Ok(None);
        };
        let metadata_json: Option<String> = db
            .query_row(
                "SELECT value FROM settings WHERE key=?1",
                params![META_KEY],
                |row| row.get(0),
            )
            .optional()?;
        let imported_at = metadata_json
            .map(|value| {
                serde_json::from_str::<PromptCatalogStatus>(&value).map_err(CoreError::from)
            })
            .transpose()?
            .and_then(|status| status.imported_at);
        let counts = catalog.counts();
        Ok(Some(PromptCatalogStatus {
            imported: true,
            tags: counts.tags as u64,
            characters: counts.characters as u64,
            styles: counts.styles as u64,
            source_label: Some("Local prompt catalogue".into()),
            imported_at,
        }))
    }

    pub fn parse_prompt_text(
        &self,
        request: PromptTextRequest,
    ) -> Result<prompt_workbench::ParsedPrompt, PromptServiceError> {
        if request.text.len() > MAX_PROMPT_TEXT_BYTES {
            return Err(PromptServiceError::InvalidRequest(
                "text exceeds the 64 KiB prompt limit".into(),
            ));
        }
        let catalog = self.prompt_catalog()?;
        Ok(catalog.parse_prompt_text_with_nsfw(&request.text, request.show_nsfw))
    }

    pub fn compile_prompt_draft(
        &self,
        draft: Value,
        formats: &[String],
        include_negative: bool,
    ) -> Result<PromptOutputsResponse, PromptServiceError> {
        let catalog = self.prompt_catalog()?;
        let draft = draft_from_value(draft, &catalog)?;
        compile_prompt_draft_with_catalog(draft, &catalog, formats, include_negative)
    }

    /// Resolves non-secret profile metadata; request.text_model is intentionally ignored.
    pub fn prepare_prompt_expansion(
        &self,
        request: &PromptExpandRequest,
    ) -> Result<PromptExpansionPlan, PromptServiceError> {
        let profile_id = request.profile_id.trim();
        if profile_id.is_empty() || profile_id.len() > 128 || request.prompt.trim().is_empty() {
            return Err(PromptServiceError::InvalidRequest(
                "profileId and prompt are required".into(),
            ));
        }
        if request.prompt.len() > MAX_PROMPT_TEXT_BYTES {
            return Err(PromptServiceError::InvalidRequest(
                "prompt exceeds the 64 KiB prompt limit".into(),
            ));
        }

        let db = self
            .db
            .lock()
            .map_err(|_| PromptServiceError::StoreUnavailable)?;
        let row = db.query_row(
            "SELECT provider, base_url, text_model FROM profiles WHERE id=?1",
            params![profile_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        );
        let (provider, base_url, configured_text_model) = match row {
            Ok(profile) => profile,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                return Err(PromptServiceError::ProfileNotFound);
            }
            Err(error) => return Err(error.into()),
        };
        if !matches!(provider.as_str(), "openai" | "openai-compat") {
            return Err(PromptServiceError::UnsupportedProfile);
        }
        let text_model = configured_text_model
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or(PromptServiceError::TextModelUnavailable)?
            .trim();
        if text_model.len() > 256 || text_model.chars().any(char::is_control) {
            return Err(PromptServiceError::TextModelUnavailable);
        }
        let base_url = validate_prompt_base_url(&base_url)?;
        Ok(PromptExpansionPlan {
            profile_id: profile_id.to_owned(),
            provider,
            base_url,
            text_model: text_model.to_owned(),
            prompt: request.prompt.clone(),
            nsfw: request.nsfw,
        })
    }

    /// Expands with the selected profile's configured text model and runtime credential.
    pub async fn expand_prompt(
        &self,
        request: &PromptExpandRequest,
    ) -> Result<PromptExpansionResult, PromptServiceError> {
        let plan = self.prepare_prompt_expansion(request)?;
        let api_key = self
            .resolve_provider_credential(&plan.profile_id)
            .map_err(|_| PromptServiceError::CredentialUnavailable)?;
        if api_key.is_empty()
            || api_key.len() > MAX_PROVIDER_CREDENTIAL_BYTES
            || api_key.bytes().any(|byte| !(0x21..=0x7e).contains(&byte))
        {
            return Err(PromptServiceError::CredentialUnavailable);
        }

        let endpoint = prompt_chat_completions_endpoint(&plan.base_url)?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(PROMPT_PROVIDER_TIMEOUT)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| PromptServiceError::ProviderUnavailable)?;
        let safety = if plan.nsfw {
            "The user allows mature adult themes. Do not depict minors in sexual contexts."
        } else {
            "Do not add sexualized nudity or explicit sexual details."
        };
        let body = serde_json::json!({
            "model": plan.text_model,
            "messages": [
                {"role": "system", "content": format!(
                    "Expand the image-generation prompt with specific visual details while preserving its intent. Return only the expanded prompt, without commentary or markdown. {safety}"
                )},
                {"role": "user", "content": plan.prompt},
            ],
            "temperature": 0.7,
            "max_tokens": 1200,
            "stream": false,
        });
        let response = client
            .post(endpoint)
            .bearer_auth(&api_key)
            .json(&body)
            .send()
            .await
            .map_err(|_| PromptServiceError::ProviderUnavailable)?;
        drop(api_key);

        let status = response.status();
        if status.as_u16() == 429 {
            return Err(PromptServiceError::ProviderRateLimited);
        }
        if !status.is_success() {
            return Err(PromptServiceError::ProviderHttpStatus(status.as_u16()));
        }
        let response_body = read_prompt_provider_body(response).await?;
        let expanded_prompt = parse_prompt_provider_response(&response_body)?;
        Ok(PromptExpansionResult {
            expanded_prompt,
            text_model: plan.text_model,
        })
    }

    fn prompt_catalog(&self) -> Result<Catalog, PromptServiceError> {
        let db = self
            .db
            .lock()
            .map_err(|_| PromptServiceError::StoreUnavailable)?;
        read_catalog_snapshot(&db)?.ok_or(PromptServiceError::CatalogUnavailable)
    }
}

fn validate_prompt_base_url(base_url: &str) -> Result<String, PromptServiceError> {
    if base_url.len() > MAX_PROVIDER_BASE_URL_BYTES {
        return Err(PromptServiceError::InvalidProviderEndpoint);
    }
    let url =
        reqwest::Url::parse(base_url).map_err(|_| PromptServiceError::InvalidProviderEndpoint)?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(PromptServiceError::InvalidProviderEndpoint);
    }
    match url.scheme() {
        "https" => {}
        "http" => {
            let host = url
                .host_str()
                .ok_or(PromptServiceError::InvalidProviderEndpoint)?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            let host_lower = host.to_ascii_lowercase();
            let localhost = host_lower == "localhost" || host_lower.ends_with(".localhost");
            let loopback_ip = host
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback());
            if !localhost && !loopback_ip {
                return Err(PromptServiceError::InvalidProviderEndpoint);
            }
        }
        _ => return Err(PromptServiceError::InvalidProviderEndpoint),
    }
    Ok(url.to_string())
}

fn prompt_chat_completions_endpoint(base_url: &str) -> Result<reqwest::Url, PromptServiceError> {
    let mut url =
        reqwest::Url::parse(base_url).map_err(|_| PromptServiceError::InvalidProviderEndpoint)?;
    let path = format!("{}/chat/completions", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

async fn read_prompt_provider_body(
    response: reqwest::Response,
) -> Result<Vec<u8>, PromptServiceError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PROVIDER_RESPONSE_BYTES as u64)
    {
        return Err(PromptServiceError::ProviderResponseTooLarge);
    }
    super::read_limited(response, MAX_PROVIDER_RESPONSE_BYTES)
        .await
        .map_err(|error| {
            if error.message == "Image provider response exceeded the configured byte limit" {
                PromptServiceError::ProviderResponseTooLarge
            } else {
                PromptServiceError::ProviderUnavailable
            }
        })
}

fn parse_prompt_provider_response(body: &[u8]) -> Result<String, PromptServiceError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| PromptServiceError::ProviderResponseInvalid)?;
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .ok_or(PromptServiceError::ProviderResponseInvalid)?;
    if content.len() > MAX_EXPANDED_PROMPT_BYTES {
        return Err(PromptServiceError::ProviderResponseTooLarge);
    }
    Ok(content.to_owned())
}

fn read_catalog_snapshot(db: &Connection) -> Result<Option<Catalog>, PromptServiceError> {
    let serialized: Option<String> = db
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            params![SNAPSHOT_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(serialized) = serialized else {
        return Ok(None);
    };
    if serialized.len() > MAX_SNAPSHOT_BYTES {
        return Err(PromptServiceError::CorruptSnapshot);
    }
    let snapshot: PromptCatalogSnapshot =
        serde_json::from_str(&serialized).map_err(|_| PromptServiceError::CorruptSnapshot)?;
    if snapshot.version != 1 {
        return Err(PromptServiceError::CorruptSnapshot);
    }
    Catalog::new(snapshot.entries, snapshot.styles)
        .map(Some)
        .map_err(|_| PromptServiceError::CorruptSnapshot)
}

fn normalize_catalog(catalog: Catalog) -> Result<Catalog, PromptServiceError> {
    let mut entries = catalog.entries().to_vec();
    let mut seen_entries = std::collections::HashSet::new();
    for entry in &mut entries {
        entry.zh = entry.zh.trim().to_owned();
        entry.en = entry.en.trim().to_owned();
        entry.cat = entry.cat.trim().to_owned();
        entry.sub = entry
            .sub
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        normalize_appearance(&mut entry.app);
        let key = entry.en.to_lowercase();
        if !seen_entries.insert(key.clone()) {
            return Err(PromptServiceError::Import(ImportError::DuplicateRecord {
                file: "catalogue".into(),
                key,
            }));
        }
    }

    let mut styles = catalog.styles().to_vec();
    let mut seen_styles = std::collections::HashSet::new();
    for style in &mut styles {
        style.tag = style.tag.trim().to_owned();
        style.zh = style.zh.trim().to_owned();
        style.desc = style
            .desc
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let key = style.tag.to_lowercase();
        if !seen_styles.insert(key.clone()) {
            return Err(PromptServiceError::Import(ImportError::DuplicateRecord {
                file: "styles.json".into(),
                key,
            }));
        }
    }
    Ok(Catalog::new(entries, styles)?)
}

fn normalize_appearance(appearance: &mut CharacterAppearance) {
    appearance.hair = appearance.hair.trim().to_owned();
    appearance.eyes = appearance.eyes.trim().to_owned();
    appearance.outfit = appearance.outfit.trim().to_owned();
    appearance.body = appearance.body.trim().to_owned();
    appearance.chest = appearance.chest.trim().to_owned();
}

fn draft_from_value(value: Value, catalog: &Catalog) -> Result<PromptDraft, PromptServiceError> {
    let draft = match value {
        Value::String(text) => {
            if text.len() > MAX_PROMPT_TEXT_BYTES {
                return Err(PromptServiceError::InvalidRequest(
                    "draft exceeds the 64 KiB prompt limit".into(),
                ));
            }
            let parsed = catalog.parse_prompt_text_with_nsfw(&text, false);
            PromptDraft {
                text,
                characters: parsed.characters,
                tags: parsed.tags,
                ..PromptDraft::default()
            }
        }
        Value::Object(_) => serde_json::from_value(value).map_err(|_| {
            PromptServiceError::InvalidRequest(
                "draft object does not match the PromptDraft structure".into(),
            )
        })?,
        _ => {
            return Err(PromptServiceError::InvalidRequest(
                "draft must be a string or a PromptDraft object".into(),
            ));
        }
    };
    Ok(draft)
}

fn validate_draft(draft: &PromptDraft) -> Result<(), PromptServiceError> {
    if draft.text.len() > MAX_PROMPT_TEXT_BYTES || draft.negative.len() > MAX_PROMPT_TEXT_BYTES {
        return Err(PromptServiceError::InvalidRequest(
            "draft text and negative prompt must each be at most 64 KiB".into(),
        ));
    }
    if draft.tags.len() > MAX_DRAFT_TAGS || draft.characters.len() > MAX_DRAFT_CHARACTERS {
        return Err(PromptServiceError::InvalidRequest(
            "draft has too many tags or characters".into(),
        ));
    }
    Ok(())
}

fn normalize_formats(formats: &[String]) -> Result<Vec<&'static str>, PromptServiceError> {
    let mut normalized = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for format in formats {
        let format = match format.trim().to_ascii_lowercase().as_str() {
            "moss" => "moss",
            "wai" => "wai",
            "pony" => "pony",
            "animagine" => "animagine",
            "krea" => "krea",
            _ => {
                return Err(PromptServiceError::InvalidRequest(format!(
                    "Unsupported prompt format: {}",
                    format.trim()
                )));
            }
        };
        if seen.insert(format) {
            normalized.push(format);
        }
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};

    fn mock_core(base_url: String, text_model: Option<&str>) -> (StudioCore, std::path::PathBuf) {
        let root =
            std::env::temp_dir().join(format!("studio-prompt-expand-{}", uuid::Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(root.join("core")).unwrap();
        core.upsert_profile(
            "prompt-test",
            studio_api::ProfileUpsertRequest {
                label: "Local prompt mock".into(),
                provider: "openai-compat".into(),
                base_url,
                model: "image-only-model".into(),
                text_model: text_model.map(str::to_owned),
                models: Default::default(),
            },
        )
        .unwrap();
        (core, root)
    }

    fn expansion_request() -> PromptExpandRequest {
        PromptExpandRequest {
            profile_id: "prompt-test".into(),
            text_model: Some("caller-override-must-not-win".into()),
            prompt: "blue hour portrait on a rooftop".into(),
            nsfw: false,
        }
    }

    fn spawn_mock_provider(
        status: u16,
        body: Vec<u8>,
        location: Option<String>,
        declared_length: Option<usize>,
    ) -> (String, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_mock_request(&mut stream);
            let reason = match status {
                200 => "OK",
                302 => "Found",
                429 => "Too Many Requests",
                _ => "Mock",
            };
            let mut headers = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                declared_length.unwrap_or(body.len()),
            );
            if let Some(location) = location {
                headers.push_str(&format!("Location: {location}\r\n"));
            }
            headers.push_str("\r\n");
            stream.write_all(headers.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            request
        });
        (format!("http://{address}/v1"), task)
    }

    fn read_mock_request(stream: &mut TcpStream) -> Vec<u8> {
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

    fn synthetic_catalog() -> Catalog {
        Catalog::new(
            vec![
                PromptCatalogEntry {
                    zh: "青衣人".into(),
                    en: "sample_person".into(),
                    cat: "角色".into(),
                    ..PromptCatalogEntry::default()
                },
                PromptCatalogEntry {
                    zh: "屋顶".into(),
                    en: "rooftop".into(),
                    cat: "场景".into(),
                    ..PromptCatalogEntry::default()
                },
            ],
            vec![PromptStyleEntry {
                tag: "line_art".into(),
                zh: "线稿风".into(),
                desc: None,
            }],
        )
        .unwrap()
    }

    #[test]
    fn prompt_endpoint_allows_https_and_loopback_http_only() {
        assert!(validate_prompt_base_url("https://api.example.test/v1").is_ok());
        assert!(validate_prompt_base_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_prompt_base_url("http://[::1]:8080/v1").is_ok());
        assert!(validate_prompt_base_url("http://provider.localhost:8080/v1").is_ok());
        assert!(matches!(
            validate_prompt_base_url("http://provider.example/v1"),
            Err(PromptServiceError::InvalidProviderEndpoint)
        ));
        assert!(matches!(
            validate_prompt_base_url("https://user:pass@api.example.test/v1"),
            Err(PromptServiceError::InvalidProviderEndpoint)
        ));
    }

    #[test]
    fn expansion_requires_configured_text_model_even_if_request_supplies_one() {
        let (core, root) = mock_core("https://api.example.test/v1".into(), None);
        assert!(matches!(
            core.prepare_prompt_expansion(&expansion_request()),
            Err(PromptServiceError::TextModelUnavailable)
        ));
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn expansion_posts_configured_model_to_chat_completions() {
        let response = br#"{"choices":[{"message":{"content":"Expanded prompt"}}]}"#.to_vec();
        let (base_url, server) = spawn_mock_provider(200, response, None, None);
        let (core, root) = mock_core(base_url, Some("configured-chat-model"));
        let result = core.expand_prompt(&expansion_request()).await.unwrap();
        assert_eq!(result.expanded_prompt, "Expanded prompt");
        assert_eq!(result.text_model, "configured-chat-model");

        let raw_request = server.join().unwrap();
        let header_end = raw_request
            .windows(4)
            .position(|window| window == [13, 10, 13, 10])
            .unwrap();
        let headers = String::from_utf8_lossy(&raw_request[..header_end]).to_ascii_lowercase();
        assert!(headers.contains("post /v1/chat/completions http/1.1"));
        assert!(headers.contains("authorization: bearer local-test-provider-key"));
        let body: Value = serde_json::from_slice(&raw_request[header_end + 4..]).unwrap();
        assert_eq!(body["model"], "configured-chat-model");
        assert_eq!(
            body["messages"][1]["content"],
            "blue hour portrait on a rooftop"
        );
        assert_eq!(body["stream"], false);
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn expansion_does_not_follow_redirects() {
        let (base_url, server) = spawn_mock_provider(
            302,
            b"{}".to_vec(),
            Some("http://127.0.0.1:9/redirect-target".into()),
            None,
        );
        let (core, root) = mock_core(base_url, Some("configured-chat-model"));
        assert!(matches!(
            core.expand_prompt(&expansion_request()).await,
            Err(PromptServiceError::ProviderHttpStatus(302))
        ));
        let request = server.join().unwrap();
        assert!(String::from_utf8_lossy(&request).contains("POST /v1/chat/completions"));
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn expansion_rejects_rate_limit_and_oversized_response_without_body_leaks() {
        let (base_url, server) =
            spawn_mock_provider(429, b"secret provider detail".to_vec(), None, None);
        let (core, root) = mock_core(base_url, Some("configured-chat-model"));
        assert!(matches!(
            core.expand_prompt(&expansion_request()).await,
            Err(PromptServiceError::ProviderRateLimited)
        ));
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(root).unwrap();

        let (base_url, server) = spawn_mock_provider(
            200,
            b"{}".to_vec(),
            None,
            Some(MAX_PROVIDER_RESPONSE_BYTES + 1),
        );
        let (core, root) = mock_core(base_url, Some("configured-chat-model"));
        assert!(matches!(
            core.expand_prompt(&expansion_request()).await,
            Err(PromptServiceError::ProviderResponseTooLarge)
        ));
        let _ = server.join().unwrap();
        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provider_response_parser_requires_chat_completion_content() {
        assert!(matches!(
            parse_prompt_provider_response(b"not json"),
            Err(PromptServiceError::ProviderResponseInvalid)
        ));
        assert!(matches!(
            parse_prompt_provider_response(br#"{"choices":[]}"#),
            Err(PromptServiceError::ProviderResponseInvalid)
        ));
        let oversized = json!({
            "choices": [{"message": {"content": "x".repeat(MAX_EXPANDED_PROMPT_BYTES + 1)}}]
        });
        let bytes = serde_json::to_vec(&oversized).unwrap();
        assert!(matches!(
            parse_prompt_provider_response(&bytes),
            Err(PromptServiceError::ProviderResponseTooLarge)
        ));
    }

    #[test]
    fn string_draft_is_parsed_with_safe_defaults_and_selected_formats() {
        let catalog = synthetic_catalog();
        let draft = draft_from_value(Value::String("青衣人, rooftop".into()), &catalog).unwrap();
        assert_eq!(draft.characters[0].en, "sample_person");
        assert!(draft.tags.iter().any(|tag| tag.en == "rooftop"));
        assert!(!draft.nsfw);
        assert_eq!(draft.negative_level, prompt_workbench::NegativeLevel::Full);
        let result =
            compile_prompt_draft_with_catalog(draft, &catalog, &["wai".into()], true).unwrap();
        assert_eq!(result.outputs.len(), 1);
        assert_eq!(result.outputs[0].format, "wai");
        assert!(!result.outputs[0].negative.is_empty());
    }

    #[test]
    fn structured_draft_preserves_fields_and_can_disable_negative_output() {
        let catalog = synthetic_catalog();
        let draft = draft_from_value(
            json!({
                "text": "test",
                "density": "compact",
                "negativeLevel": "compact",
                "characters": [{"id":"custom:person","zh":"青衣人","en":"sample_person","source":"custom"}],
                "tags": [{"en":"rooftop","zh":"屋顶","category":"场景","weight":1.4}]
            }),
            &catalog,
        )
        .unwrap();
        assert_eq!(draft.density, prompt_workbench::PromptDensity::Compact);
        assert_eq!(draft.tags[0].weight, 1.4);
        let result = compile_prompt_draft_with_catalog(
            draft,
            &catalog,
            &["moss".into(), "krea".into()],
            false,
        )
        .unwrap();
        assert_eq!(result.outputs.len(), 2);
        assert!(
            result
                .outputs
                .iter()
                .all(|output| output.negative.is_empty())
        );
    }

    #[test]
    fn empty_catalogue_is_unknown_and_invalid_import_preserves_local_settings() {
        let root =
            std::env::temp_dir().join(format!("studio-prompt-service-{}", uuid::Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(root.join("core")).unwrap();
        let source = root.join("catalogue");
        let empty = root.join("empty");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&empty).unwrap();

        assert!(core.prompt_catalog_state().unwrap().is_none());
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "INSERT INTO settings(key, value) VALUES('user.preference', 'retain-me')",
                [],
            )
            .unwrap();
        }
        std::fs::write(
            source.join("tags_cn.json"),
            r#"{"tags":[{"zh":"屋顶","en":"rooftop","cat":"场景"}]}"#,
        )
        .unwrap();
        std::fs::write(
            source.join("styles.json"),
            r#"{"styles":[{"tag":"line_art","zh":"线稿风"}]}"#,
        )
        .unwrap();

        let imported = core.import_prompt_catalog(&source).unwrap();
        assert_eq!(imported.source_label, "Local prompt catalogue");
        assert!(
            !imported
                .source_label
                .contains(source.to_string_lossy().as_ref())
        );
        assert_eq!(core.prompt_catalog_state().unwrap().unwrap().tags, 1);
        {
            let db = core.db.lock().unwrap();
            let retained: String = db
                .query_row(
                    "SELECT value FROM settings WHERE key='user.preference'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(retained, "retain-me");
        }

        let error = core.import_prompt_catalog(&empty).unwrap_err();
        assert!(matches!(
            error,
            PromptServiceError::Import(ImportError::MissingFile { file })
                if file == "tags_cn.json"
        ));
        assert_eq!(core.prompt_catalog_state().unwrap().unwrap().tags, 1);

        drop(core);
        std::fs::remove_dir_all(root).unwrap();
    }
}

fn compile_prompt_draft_with_catalog(
    draft: PromptDraft,
    catalog: &Catalog,
    formats: &[String],
    include_negative: bool,
) -> Result<PromptOutputsResponse, PromptServiceError> {
    validate_draft(&draft)?;
    let requested = normalize_formats(formats)?;
    let compiled = compile_prompt_with_negative(&draft, catalog, include_negative);
    let outputs = requested
        .into_iter()
        .map(|format| {
            let output = match format {
                "moss" => &compiled.moss,
                "wai" => &compiled.wai,
                "pony" => &compiled.pony,
                "animagine" => &compiled.animagine,
                "krea" => &compiled.krea,
                _ => unreachable!("formats are validated before compilation"),
            };
            PromptOutputItem {
                format: format.into(),
                positive: output.positive.clone(),
                negative: output.negative.clone(),
            }
        })
        .collect();
    Ok(PromptOutputsResponse { outputs })
}
