use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;

const MIB: u64 = 1024 * 1024;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ComfyError {
    #[error("ComfyUI is not configured")]
    NotConfigured,
    #[error(
        "ComfyUI endpoint must be an HTTP loopback IP URL without credentials, query, or fragment"
    )]
    InvalidEndpoint,
    #[error("ComfyUI timeout must be between 100 and 120000 milliseconds")]
    InvalidTimeout,
    #[error("ComfyUI process launch is not configured")]
    LaunchNotConfigured,
    #[error("ComfyUI is already reachable but is not owned by this Studio process")]
    InstanceNotOwned,
    #[error("This Studio process has no owned ComfyUI child to stop")]
    NoOwnedProcess,
    #[error("ComfyUI process state lock is poisoned")]
    ProcessLock,
    #[error("ComfyUI process operation failed")]
    Process(#[source] std::io::Error),
    #[error("ComfyUI transport failed: {0}")]
    Transport(String),
    #[error("ComfyUI returned HTTP {0}")]
    HttpStatus(u16),
    #[error("ComfyUI response was not valid JSON")]
    InvalidResponse,
    #[error("No selected local ComfyUI workflow is configured")]
    WorkflowNotSelected,
    #[error("Selected ComfyUI workflow '{0}' is not available")]
    WorkflowNotFound(String),
    #[error("Selected ComfyUI workflow is invalid: {0}")]
    InvalidWorkflow(String),
    #[error("Prompt must not be empty")]
    EmptyPrompt,
    #[error("ComfyUI did not return a prompt_id")]
    MissingPromptId,
    #[error("ComfyUI completed without an output image")]
    MissingOutputImage,
    #[error("ComfyUI response exceeded the configured byte limit")]
    ResponseTooLarge,
    #[error("ComfyUI workflow failed")]
    WorkflowFailed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyConfig {
    /// Numeric loopback URL, for example http://127.0.0.1:8188.
    pub base_url: Option<String>,
    pub timeout_ms: u64,
    pub launch: Option<ComfyLaunchSpec>,
    pub selected_workflow: Option<String>,
    #[serde(default)]
    pub workflows: BTreeMap<String, SelectedWorkflow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyLaunchSpec {
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    pub working_directory: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedWorkflow {
    /// ComfyUI API-format graph loaded from a user-selected local workflow.
    pub graph: Value,
    pub positive_prompt: PromptBinding,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptBinding {
    pub node_id: String,
    pub input_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComfyGenerateRequest {
    pub prompt: String,
    pub workflow: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyPromptReceipt {
    pub prompt_id: String,
    pub workflow_id: String,
    pub client_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComfyUiStatus {
    pub configured: bool,
    pub available: Option<bool>,
    pub phase: Option<String>,
    pub model_loaded: Option<bool>,
    pub vram_total_mib: Option<u64>,
    pub vram_used_mib: Option<u64>,
    pub reason: Option<String>,
    pub observed_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComfyAction {
    Status,
    Start,
    Idle,
    Stop,
}

#[derive(Clone, Debug)]
pub struct HttpReply {
    pub status: u16,
    pub json: Option<Value>,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct ComfyOutputImage {
    pub filename: String,
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug)]
struct OutputImageRef { filename: String, subfolder: String, kind: String }

fn first_output_image(outputs: Option<&Value>) -> Option<OutputImageRef> {
    for node in outputs?.as_object()?.values() {
        let Some(images) = node.get("images").and_then(Value::as_array) else { continue; };
        for image in images {
            let Some(filename) = image.get("filename").and_then(Value::as_str) else { continue; };
            // ComfyUI preview images may omit metadata or be marked as temp.
            // Archive only entries explicitly declared as final output images.
            let Some(kind) = image.get("type").and_then(Value::as_str) else { continue; };
            if kind != "output" || filename.is_empty() || filename.len() > 255 || filename.contains('/') || filename.contains('\\') || filename.chars().any(char::is_control) { continue; }
            let subfolder = image.get("subfolder").and_then(Value::as_str).unwrap_or("");
            if subfolder.len() > 1024 || subfolder.starts_with('/') || subfolder.starts_with('\\') || subfolder.split('/').any(|part| part == "..") || subfolder.split('\\').any(|part| part == "..") || subfolder.chars().any(char::is_control) { continue; }
            return Some(OutputImageRef { filename: filename.to_owned(), subfolder: subfolder.to_owned(), kind: kind.to_owned() });
        }
    }
    None
}

fn image_media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { "image/png" }
    else if bytes.starts_with(&[0xff, 0xd8, 0xff]) { "image/jpeg" }
    else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { "image/webp" }
    else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { "image/gif" }
    else { "application/octet-stream" }
}

pub trait ComfyTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        method: &'static str,
        url: Url,
        body: Option<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>>;
}

struct ReqwestTransport {
    client: reqwest::Client,
}

impl ComfyTransport for ReqwestTransport {
    fn send<'a>(
        &'a self,
        method: &'static str,
        url: Url,
        body: Option<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|error| error.to_string())?;
            let mut request = self.client.request(method, url);
            if let Some(body) = body {
                request = request.json(&body);
            }
            let response = request.send().await.map_err(|error| {
                if error.is_timeout() {
                    "request timed out".to_owned()
                } else if error.is_connect() {
                    "connection failed".to_owned()
                } else {
                    "request failed".to_owned()
                }
            })?;
            let status = response.status().as_u16();
            if response.content_length().is_some_and(|length| length > MAX_RESPONSE_BYTES as u64) {
                return Err("response exceeded byte limit".to_owned());
            }
            let mut response = response;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| "response read failed".to_owned())? {
                if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                    return Err("response exceeded byte limit".to_owned());
                }
                bytes.extend_from_slice(&chunk);
            }
            let json = serde_json::from_slice(&bytes).ok();
            Ok(HttpReply { status, json, bytes })
        })
    }
}

pub struct ComfyService {
    config: ComfyConfig,
    base_url: Option<Url>,
    transport: Arc<dyn ComfyTransport>,
    owned_child: Mutex<Option<Box<dyn OwnedProcess>>>,
    phase: Mutex<Option<String>>,
}

impl ComfyService {
    pub fn new(config: ComfyConfig) -> Result<Self, ComfyError> {
        validate_timeout(config.timeout_ms)?;
        let base_url = config
            .base_url
            .as_deref()
            .map(parse_loopback_url)
            .transpose()?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(config.timeout_ms))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| ComfyError::Transport(error.to_string()))?;
        Ok(Self::with_transport_and_url(
            config,
            base_url,
            Arc::new(ReqwestTransport { client }),
        ))
    }

    /// Injection point for deterministic tests and alternate in-process transports.
    pub fn with_transport(
        config: ComfyConfig,
        transport: Arc<dyn ComfyTransport>,
    ) -> Result<Self, ComfyError> {
        validate_timeout(config.timeout_ms)?;
        let base_url = config
            .base_url
            .as_deref()
            .map(parse_loopback_url)
            .transpose()?;
        Ok(Self::with_transport_and_url(config, base_url, transport))
    }

    fn with_transport_and_url(
        config: ComfyConfig,
        base_url: Option<Url>,
        transport: Arc<dyn ComfyTransport>,
    ) -> Self {
        Self {
            config,
            base_url,
            transport,
            owned_child: Mutex::new(None),
            phase: Mutex::new(None),
        }
    }

    pub async fn status(&self) -> ComfyUiStatus {
        let Some(url) = self.endpoint("system_stats") else {
            return status_unconfigured();
        };
        let observed_at = chrono::Utc::now().to_rfc3339();
        let reply = match self.transport.send("GET", url, None).await {
            Ok(reply) => reply,
            Err(error) => {
                return ComfyUiStatus {
                    configured: true,
                    available: Some(false),
                    phase: self.current_phase().or_else(|| Some("unreachable".into())),
                    model_loaded: None,
                    vram_total_mib: None,
                    vram_used_mib: None,
                    reason: Some(format!("ComfyUI /system_stats request failed: {error}")),
                    observed_at: Some(observed_at),
                };
            }
        };
        if !(200..300).contains(&reply.status) {
            return ComfyUiStatus {
                configured: true,
                available: Some(false),
                phase: self.current_phase().or_else(|| Some("unreachable".into())),
                model_loaded: None,
                vram_total_mib: None,
                vram_used_mib: None,
                reason: Some(format!(
                    "ComfyUI /system_stats returned HTTP {}",
                    reply.status
                )),
                observed_at: Some(observed_at),
            };
        }
        let Some(body) = reply.json else {
            return ComfyUiStatus {
                configured: true,
                available: Some(false),
                phase: self.current_phase().or_else(|| Some("unreachable".into())),
                model_loaded: None,
                vram_total_mib: None,
                vram_used_mib: None,
                reason: Some("ComfyUI /system_stats response was not JSON".into()),
                observed_at: Some(observed_at),
            };
        };
        let (vram_total_mib, vram_used_mib) = parse_vram_mib(&body);
        let reason = if vram_total_mib.is_none() {
            Some("ComfyUI responded but reported no usable device VRAM metrics; model state is not exposed by /system_stats".into())
        } else {
            Some("Model-loaded state is not exposed by /system_stats".into())
        };
        ComfyUiStatus {
            configured: true,
            available: Some(true),
            phase: self.current_phase().or_else(|| Some("running".into())),
            model_loaded: None,
            vram_total_mib,
            vram_used_mib,
            reason,
            observed_at: Some(observed_at),
        }
    }

    pub async fn perform_action(&self, action: ComfyAction) -> Result<ComfyUiStatus, ComfyError> {
        match action {
            ComfyAction::Status => Ok(self.status().await),
            ComfyAction::Start => self.start().await,
            ComfyAction::Idle => self.idle().await,
            ComfyAction::Stop => {
                self.stop()?;
                Ok(self.status().await)
            }
        }
    }

    /// Starts only a child spawned and retained by this service. It never looks up a port owner.
    pub async fn start(&self) -> Result<ComfyUiStatus, ComfyError> {
        if self.base_url.is_none() {
            return Err(ComfyError::NotConfigured);
        }
        let spec = self
            .config
            .launch
            .as_ref()
            .ok_or(ComfyError::LaunchNotConfigured)?;
        let already_owned = {
            let mut child = self
                .owned_child
                .lock()
                .map_err(|_| ComfyError::ProcessLock)?;
            if let Some(process) = child.as_mut() {
                if process.is_running().map_err(ComfyError::Process)? {
                    true
                } else {
                    *child = None;
                    false
                }
            } else {
                false
            }
        };
        if already_owned {
            return Ok(self.status().await);
        }
        if self.status().await.available == Some(true) {
            return Err(ComfyError::InstanceNotOwned);
        }
        let mut command = Command::new(&spec.executable);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(cwd) = &spec.working_directory {
            command.current_dir(cwd);
        }
        let child = command.spawn().map_err(ComfyError::Process)?;
        *self
            .owned_child
            .lock()
            .map_err(|_| ComfyError::ProcessLock)? = Some(Box::new(child));
        self.set_phase(Some("starting".into()))?;
        Ok(ComfyUiStatus {
            configured: true,
            available: None,
            phase: Some("starting".into()),
            model_loaded: None,
            vram_total_mib: None,
            vram_used_mib: None,
            reason: Some(
                "Studio spawned the configured ComfyUI process; readiness is still being checked"
                    .into(),
            ),
            observed_at: Some(chrono::Utc::now().to_rfc3339()),
        })
    }

    /// Sends ComfyUI's /free request. It leaves the process alive.
    pub async fn idle(&self) -> Result<ComfyUiStatus, ComfyError> {
        if self.base_url.is_none() {
            return Err(ComfyError::NotConfigured);
        }
        let before = self.status().await;
        if before.available != Some(true) {
            return Err(ComfyError::Transport(
                before
                    .reason
                    .unwrap_or_else(|| "ComfyUI is unreachable".into()),
            ));
        }
        let url = self.endpoint("free").ok_or(ComfyError::NotConfigured)?;
        let reply = self
            .transport
            .send(
                "POST",
                url,
                Some(json!({
                    "unload_models": true,
                    "free_memory": true
                })),
            )
            .await
            .map_err(ComfyError::Transport)?;
        if !(200..300).contains(&reply.status) {
            return Err(ComfyError::HttpStatus(reply.status));
        }
        self.set_phase(Some("idle".into()))?;
        let mut after = self.status().await;
        after.phase = Some("idle".into());
        Ok(after)
    }

    /// Terminates only the in-memory child handle created by start on this service.
    pub fn stop(&self) -> Result<(), ComfyError> {
        let mut slot = self
            .owned_child
            .lock()
            .map_err(|_| ComfyError::ProcessLock)?;
        let Some(mut child) = slot.take() else {
            return Err(ComfyError::NoOwnedProcess);
        };
        if let Err(error) = child.terminate() {
            *slot = Some(child);
            return Err(ComfyError::Process(error));
        }
        self.set_phase(Some("stopped".into()))?;
        Ok(())
    }

    pub async fn generate(
        &self,
        request: ComfyGenerateRequest,
    ) -> Result<ComfyPromptReceipt, ComfyError> {
        let prompt = request.prompt.trim();
        if prompt.is_empty() {
            return Err(ComfyError::EmptyPrompt);
        }
        let workflow_id = request
            .workflow
            .or_else(|| self.config.selected_workflow.clone())
            .ok_or(ComfyError::WorkflowNotSelected)?;
        let graph = if workflow_id == crate::danfang::WORKFLOW_ID
            && !self.config.workflows.contains_key(&workflow_id)
        {
            let params = crate::danfang::DanfangParams {
                prompt: prompt.to_owned(),
                ..Default::default()
            };
            crate::danfang::graph(&params, None, None)
                .map_err(|message| ComfyError::InvalidWorkflow(message.into()))?
                .0
        } else {
            let workflow = self
                .config
                .workflows
                .get(&workflow_id)
                .ok_or_else(|| ComfyError::WorkflowNotFound(workflow_id.clone()))?;
            apply_prompt_binding(&workflow.graph, &workflow.positive_prompt, prompt)?
        };
        let url = self.endpoint("prompt").ok_or(ComfyError::NotConfigured)?;
        let client_id = Uuid::new_v4().to_string();
        let reply = self
            .transport
            .send(
                "POST",
                url,
                Some(json!({
                    "prompt": graph,
                    "client_id": client_id
                })),
            )
            .await
            .map_err(ComfyError::Transport)?;
        if !(200..300).contains(&reply.status) {
            return Err(ComfyError::HttpStatus(reply.status));
        }
        let body = reply.json.ok_or(ComfyError::InvalidResponse)?;
        if body.get("node_errors").is_some_and(|errors| {
            !errors.is_null() && errors.as_object().is_some_and(|o| !o.is_empty())
        }) {
            return Err(ComfyError::Transport(
                "ComfyUI rejected one or more workflow nodes".into(),
            ));
        }
        let prompt_id = body
            .get("prompt_id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or(ComfyError::MissingPromptId)?;
        self.set_phase(Some("running".into()))?;
        Ok(ComfyPromptReceipt {
            prompt_id: prompt_id.to_owned(),
            workflow_id,
            client_id,
        })
    }

    pub async fn history(&self, prompt_id: &str) -> Result<Value, ComfyError> {
        if prompt_id.is_empty() || prompt_id.len() > 200 || prompt_id.chars().any(char::is_control)
        {
            return Err(ComfyError::InvalidResponse);
        }
        let mut url = self.base_url.clone().ok_or(ComfyError::NotConfigured)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| ComfyError::InvalidEndpoint)?;
            segments.pop_if_empty().push("history").push(prompt_id);
        }
        let reply = self
            .transport
            .send("GET", url, None)
            .await
            .map_err(ComfyError::Transport)?;
        if !(200..300).contains(&reply.status) {
            return Err(ComfyError::HttpStatus(reply.status));
        }
        if reply.bytes.len() > MAX_HISTORY_BYTES {
            return Err(ComfyError::ResponseTooLarge);
        }
        reply.json.ok_or(ComfyError::InvalidResponse)
    }

    /// Waits for the completed history entry and downloads only its first output image.
    pub async fn completed_output(&self, prompt_id: &str) -> Result<ComfyOutputImage, ComfyError> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.config.timeout_ms);
        loop {
            let history = self.history(prompt_id).await?;
            if let Some(entry) = history.get(prompt_id) {
                let status = entry.get("status");
                if status.and_then(|s| s.get("status_str")).and_then(Value::as_str) == Some("error") {
                    return Err(ComfyError::WorkflowFailed);
                }
                if status.and_then(|s| s.get("completed")).and_then(Value::as_bool) == Some(true) {
                    let Some(output) = first_output_image(entry.get("outputs")) else {
                        return Err(ComfyError::MissingOutputImage);
                    };
                    let mut url = self.endpoint("view").ok_or(ComfyError::NotConfigured)?;
                    url.query_pairs_mut()
                        .append_pair("filename", &output.filename)
                        .append_pair("subfolder", &output.subfolder)
                        .append_pair("type", &output.kind);
                    let reply = self.transport.send("GET", url, None).await.map_err(ComfyError::Transport)?;
                    if !(200..300).contains(&reply.status) { return Err(ComfyError::HttpStatus(reply.status)); }
                    if reply.bytes.is_empty() || reply.bytes.len() > MAX_RESPONSE_BYTES { return Err(ComfyError::ResponseTooLarge); }
                    return Ok(ComfyOutputImage { filename: output.filename, media_type: image_media_type(&reply.bytes), bytes: reply.bytes });
                }
            }
            if tokio::time::Instant::now() >= deadline { return Err(ComfyError::Transport("workflow result timed out".into())); }
            tokio::time::sleep(Duration::from_millis(500).min(deadline.saturating_duration_since(tokio::time::Instant::now()))).await;
        }
    }

    fn endpoint(&self, path: &str) -> Option<Url> {
        self.base_url.as_ref()?.join(path).ok()
    }

    fn current_phase(&self) -> Option<String> {
        self.phase.lock().ok().and_then(|phase| phase.clone())
    }

    fn set_phase(&self, phase: Option<String>) -> Result<(), ComfyError> {
        *self.phase.lock().map_err(|_| ComfyError::ProcessLock)? = phase;
        Ok(())
    }
}

trait OwnedProcess: Send {
    fn is_running(&mut self) -> std::io::Result<bool>;
    fn terminate(&mut self) -> std::io::Result<()>;
}

impl OwnedProcess for Child {
    fn is_running(&mut self) -> std::io::Result<bool> {
        Ok(self.try_wait()?.is_none())
    }

    fn terminate(&mut self) -> std::io::Result<()> {
        if self.try_wait()?.is_none() {
            self.kill()?;
            self.wait()?;
        }
        Ok(())
    }
}

fn validate_timeout(timeout_ms: u64) -> Result<(), ComfyError> {
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(ComfyError::InvalidTimeout);
    }
    Ok(())
}

fn parse_loopback_url(raw: &str) -> Result<Url, ComfyError> {
    let mut url = Url::parse(raw).map_err(|_| ComfyError::InvalidEndpoint)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ComfyError::InvalidEndpoint);
    }
    let host = url.host_str().ok_or(ComfyError::InvalidEndpoint)?;
    let ip = host
        .strip_prefix('[')
        .and_then(|address| address.strip_suffix(']'))
        .unwrap_or(host)
        .parse::<IpAddr>()
        .map_err(|_| ComfyError::InvalidEndpoint)?;
    if !ip.is_loopback() {
        return Err(ComfyError::InvalidEndpoint);
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn status_unconfigured() -> ComfyUiStatus {
    ComfyUiStatus {
        configured: false,
        available: None,
        phase: None,
        model_loaded: None,
        vram_total_mib: None,
        vram_used_mib: None,
        reason: Some("ComfyUI loopback endpoint is not configured".into()),
        observed_at: Some(chrono::Utc::now().to_rfc3339()),
    }
}

/// ComfyUI reports VRAM in bytes. This matches the reference statusbar's first-device rule.
pub fn parse_vram_mib(system_stats: &Value) -> (Option<u64>, Option<u64>) {
    let Some(device) = system_stats
        .get("devices")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
    else {
        return (None, None);
    };
    let Some(total) = device
        .get("vram_total")
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
    else {
        return (None, None);
    };
    let Some(free) = device
        .get("vram_free")
        .and_then(Value::as_u64)
        .filter(|v| *v <= total)
    else {
        return (None, None);
    };
    let used = total - free;
    (Some((total + MIB / 2) / MIB), Some((used + MIB / 2) / MIB))
}

fn apply_prompt_binding(
    graph: &Value,
    binding: &PromptBinding,
    prompt: &str,
) -> Result<Value, ComfyError> {
    let mut graph = graph.clone();
    let node = graph
        .as_object_mut()
        .and_then(|nodes| nodes.get_mut(&binding.node_id))
        .ok_or_else(|| {
            ComfyError::InvalidWorkflow(format!("prompt node '{}' is missing", binding.node_id))
        })?;
    let inputs = node
        .get_mut("inputs")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            ComfyError::InvalidWorkflow(format!("node '{}' has no inputs object", binding.node_id))
        })?;
    let input = inputs.get_mut(&binding.input_name).ok_or_else(|| {
        ComfyError::InvalidWorkflow(format!(
            "input '{}' is missing on node '{}'",
            binding.input_name, binding.node_id
        ))
    })?;
    if !input.is_string() {
        return Err(ComfyError::InvalidWorkflow(format!(
            "input '{}' on node '{}' is not text",
            binding.input_name, binding.node_id
        )));
    }
    *input = Value::String(prompt.to_owned());
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockTransport {
        reply: HttpReply,
    }

    impl ComfyTransport for MockTransport {
        fn send<'a>(
            &'a self,
            _method: &'static str,
            _url: Url,
            _body: Option<Value>,
        ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>> {
            Box::pin(future::ready(Ok(self.reply.clone())))
        }
    }

    struct MockProcess {
        running: bool,
        terminated: Arc<AtomicBool>,
    }

    impl OwnedProcess for MockProcess {
        fn is_running(&mut self) -> io::Result<bool> {
            Ok(self.running)
        }

        fn terminate(&mut self) -> io::Result<()> {
            self.running = false;
            self.terminated.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    fn config() -> ComfyConfig {
        ComfyConfig {
            base_url: Some("http://127.0.0.1:8188".into()),
            timeout_ms: 2500,
            launch: None,
            selected_workflow: None,
            workflows: BTreeMap::new(),
        }
    }

    #[test]
    fn endpoint_accepts_only_loopback_ip_urls() {
        assert!(parse_loopback_url("http://127.0.0.1:8188").is_ok());
        assert!(parse_loopback_url("http://[::1]:8188/").is_ok());
        assert!(parse_loopback_url("http://192.168.1.5:8188").is_err());
        assert!(parse_loopback_url("http://user@127.0.0.1:8188").is_err());
    }

    #[test]
    fn vram_parser_keeps_missing_metrics_unknown() {
        let stats = json!({"devices":[{"vram_total": 8 * MIB, "vram_free": 3 * MIB}]});
        assert_eq!(parse_vram_mib(&stats), (Some(8), Some(5)));
        assert_eq!(parse_vram_mib(&json!({"devices":[]})), (None, None));
    }

    #[test]
    fn prompt_binding_changes_only_selected_text_input() {
        let graph = json!({
            "4":{"class_type":"CLIPTextEncode","inputs":{"text":"old","clip":["1",0]}},
            "1":{"class_type":"CheckpointLoaderSimple","inputs":{"ckpt_name":"local.safetensors"}}
        });
        let binding = PromptBinding {
            node_id: "4".into(),
            input_name: "text".into(),
        };
        let updated = apply_prompt_binding(&graph, &binding, "synthetic prompt").unwrap();
        assert_eq!(updated["4"]["inputs"]["text"], "synthetic prompt");
        assert_eq!(updated["1"]["inputs"]["ckpt_name"], "local.safetensors");
        assert_eq!(graph["4"]["inputs"]["text"], "old");
    }

    #[test]
    fn stop_uses_only_retained_process_handle() {
        let ended = Arc::new(AtomicBool::new(false));
        let mut process: Box<dyn OwnedProcess> = Box::new(MockProcess {
            running: true,
            terminated: ended.clone(),
        });
        process.terminate().unwrap();
        assert!(ended.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn failed_history_is_not_an_importable_output() {
        let history = json!({
            "failed-prompt": {
                "status": {"status_str": "error", "completed": false},
                "outputs": {"1": {"images": [{"filename": "must-not-import.png", "type": "output"}]}}
            }
        });
        let service = ComfyService::with_transport(
            ComfyConfig { base_url: Some("http://127.0.0.1:8188".into()), ..config() },
            Arc::new(MockTransport { reply: HttpReply { status: 200, bytes: history.to_string().into_bytes(), json: Some(history) } }),
        ).unwrap();
        assert!(matches!(service.completed_output("failed-prompt").await, Err(ComfyError::WorkflowFailed)));
    }

    #[test]
    fn output_selection_rejects_previews_and_missing_type() {
        let outputs = json!({
            "1": {"images": [
                {"filename": "preview.png", "type": "temp"},
                {"filename": "unknown.png"},
                {"filename": "final.png", "type": "output"}
            ]}
        });
        let output = first_output_image(Some(&outputs)).unwrap();
        assert_eq!(output.filename, "final.png");
        assert_eq!(output.kind, "output");
        assert!(first_output_image(Some(&json!({"1": {"images": [{"filename": "preview.png", "type": "temp"}]}}))).is_none());
    }

    #[tokio::test]
    async fn status_uses_mock_transport_without_network() {
        let service = ComfyService::with_transport(
            config(),
            Arc::new(MockTransport {
                reply: HttpReply {
                    status: 200,
                    json: Some(json!({"devices":[{"vram_total":2*MIB,"vram_free":MIB}]})),
                    bytes: br#"{"devices":[{"vram_total":2097152,"vram_free":1048576}]}"#.to_vec(),
                },
            }),
        )
        .unwrap();
        let status = service.status().await;
        assert_eq!(status.available, Some(true));
        assert_eq!(status.vram_used_mib, Some(1));
        assert_eq!(status.model_loaded, None);
    }
}
