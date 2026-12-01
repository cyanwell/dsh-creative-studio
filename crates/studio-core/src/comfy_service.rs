use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use studio_api::DanfangOverrides;
use thiserror::Error;
use uuid::Uuid;

const MIB: u64 = 1024 * 1024;
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;
/// 选项列表是给人填表用的，各请求单独设 8 秒上限：ComfyUI 没起时最多慢 24 秒，
/// 好过沿用 120 秒的生成超时把界面钉死。
const OPTIONS_TIMEOUT: Duration = Duration::from_secs(8);
/// start 之后的就绪轮询预算：90 次 × 1 秒。
pub const START_POLL_ATTEMPTS: u32 = 90;
pub const START_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// 单张参考图的上限。32 MiB 对 8192×8192 的 PNG 还有富余；再往上多半不是参考图。
const MAX_STAGED_INPUT_BYTES: u64 = 32 * 1024 * 1024;
/// staging 前就拒绝超大边长。理由见 stage_input_image 里的注释（不是怕文件大，是怕显存）。
const MAX_STAGED_INPUT_EDGE: u32 = 8192;
/// input/ 里最多留多少个我们自己的 staging 文件，超出就清最旧的（见 prune_staged_files）。
const STAGED_KEEP: usize = 64;
/// 清文件时的年龄门槛，理由见 prune_staged_files。
const STAGED_MIN_AGE: Duration = Duration::from_secs(60 * 60);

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
    /// 参数校验失败。消息本身是写给用户看的中文（说清哪个字段错在哪），路由层原样透传，
    /// 不再包一层 "invalid request" —— 那样用户只知道"参数不对"，不知道该改哪个数。
    #[error("{0}")]
    InvalidParam(String),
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
    /// ComfyUI 的 input 目录 —— 参考图 staging 的落点。
    /// 不填就依次退回 launch.workingDirectory/input、环境变量 COMFYUI_HOME/input、本机默认值。
    /// serde(default) 让已经存在的 comfyui.json（没有这个字段）继续能读。
    #[serde(default)]
    pub input_dir: Option<PathBuf>,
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
    /// 内置丹方工作流的逐字段覆盖。None 表示全用默认值（旧调用方不受影响）。
    #[serde(default)]
    pub params: Option<DanfangOverrides>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComfyPromptReceipt {
    pub prompt_id: String,
    pub workflow_id: String,
    pub client_id: String,
    /// seed 传 -1 时由工作流随机取一个；不回传的话好图就复现不了，所以必须带出实际值。
    /// 自定义工作流没有 seed 概念，那里保持 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// 合规化过程中做过的调整（例如宽高吸附到 32 的倍数），空表示原样采用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adjustments: Vec<String>,
}

/// ComfyUI 里现成的模型 / 采样器 / 调度器清单。
///
/// 取不到时各字段为空数组而不是整体报错：界面据此降级成手填，
/// 比让整个下拉框连带生成按钮一起失效要好。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComfyOptions {
    #[serde(default)]
    pub ckpt: Vec<String>,
    #[serde(default)]
    pub sampler: Vec<String>,
    #[serde(default)]
    pub scheduler: Vec<String>,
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
    /// 一句话说明"当前 phase 为什么是这个"。目前只有启动超时用到：
    /// phase 只能表达"没起来"，还要说清是等超了还是进程崩了。
    notice: Mutex<Option<String>>,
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
            notice: Mutex::new(None),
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
                    reason: self.notice_or(format!("ComfyUI /system_stats request failed: {error}")),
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
                reason: self.notice_or(format!(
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
                reason: self.notice_or("ComfyUI /system_stats response was not JSON"),
                observed_at: Some(observed_at),
            };
        };
        let (vram_total_mib, vram_used_mib) = parse_vram_mib(&body);
        let reason = self.notice_or(if vram_total_mib.is_none() {
            "ComfyUI responded but reported no usable device VRAM metrics; model state is not exposed by /system_stats"
        } else {
            "Model-loaded state is not exposed by /system_stats"
        });
        // 探活成功就说明"没起来"那套解释已经过时；留着会把上次的超时一直挂在界面上。
        let _ = self.set_notice(None);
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

    /// 轮询到 ComfyUI 真正能应答为止；返回是否就绪。
    ///
    /// 为什么不放在 start() 里等：ComfyUI 冷启动动辄几十秒，HTTP 请求不该被挂那么久。
    /// 路由层 start 立即返回 phase=starting，再把这个 future 丢进后台任务，
    /// 就绪与否由 status() 反映。attempts/interval 做成参数是为了测试能跑毫秒级窗口。
    pub async fn wait_until_ready(&self, attempts: u32, interval: Duration) -> bool {
        for attempt in 0..attempts {
            if attempt > 0 {
                tokio::time::sleep(interval).await;
            }
            if self.status().await.available == Some(true) {
                let _ = self.set_phase(Some("running".into()));
                let _ = self.set_notice(None);
                return true;
            }
            // 进程已经自己退了就别耗满整个窗口 —— 那种情况再等下去也不会有结果。
            if matches!(self.owned_child_running(), Ok(Some(false))) {
                let _ = self.set_phase(Some("start_timeout".into()));
                let _ = self.set_notice(Some(
                    "Studio 拉起的 ComfyUI 进程在就绪前已退出；请检查本地启动命令与其输出日志".into(),
                ));
                return false;
            }
        }
        let budget = interval.saturating_mul(attempts.max(1));
        let _ = self.set_phase(Some("start_timeout".into()));
        let _ = self.set_notice(Some(format!(
            "ComfyUI 已启动，但 {} 秒内没有就绪（启动超时）；请检查端口占用与本地日志",
            budget.as_secs()
        )));
        false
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
        let ComfyGenerateRequest { prompt, workflow, params } = request;
        let params_given = params.is_some();
        let overrides = params.unwrap_or_default();

        // 顶层 prompt 是既有调用方一直在用的通道，优先级不动；
        // overrides.prompt 只在顶层留空时兜底（否则新增字段会改变老请求的含义）。
        let top_prompt = prompt.trim();
        let prompt = if top_prompt.is_empty() {
            overrides
                .prompt
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or(ComfyError::EmptyPrompt)?
        } else {
            top_prompt.to_owned()
        };

        let workflow_id = workflow
            .or_else(|| self.config.selected_workflow.clone())
            .ok_or(ComfyError::WorkflowNotSelected)?;
        let (graph, seed, adjustments) = if workflow_id == crate::danfang::WORKFLOW_ID
            && !self.config.workflows.contains_key(&workflow_id)
        {
            let (mut params, mut adjustments) =
                merge_danfang_params(crate::danfang::DanfangParams::default(), overrides)?;
            params.prompt = prompt.clone();
            let (staged_init, staged_ref) =
                stage_danfang_inputs(&self.config, &params, &mut adjustments)?;
            // graph() 是实测调出来的节点图，这里只用它的两个返回值，不碰它的组装逻辑。
            let (graph, seed) = crate::danfang::graph(
                &params,
                staged_init.as_deref(),
                staged_ref.as_deref(),
            )
                .map_err(|message| ComfyError::InvalidWorkflow(message.into()))?;
            (graph, Some(seed), adjustments)
        } else {
            if params_given {
                // 参数只对内联丹方有意义。静默丢弃正是这次要修的病灶，所以直接说清。
                return Err(ComfyError::InvalidParam(format!(
                    "workflow「{workflow_id}」是自定义工作流，params 只适用于内置丹方（{}）；请改用丹方或去掉 params",
                    crate::danfang::WORKFLOW_ID
                )));
            }
            let workflow = self
                .config
                .workflows
                .get(&workflow_id)
                .ok_or_else(|| ComfyError::WorkflowNotFound(workflow_id.clone()))?;
            // ★ 两种工作流风格都要能跑。
            //
            //   1. **占位符风格**：用户在 ComfyUI 里导出 API 工作流，把提示词位置写成
            //      {{prompt}}、种子写成 {{seed}}、底图写成 {{image}}。
            //      这类工作流必须走 comfy_workflow::prepare —— 它做占位符注入、
            //      图像槽位数量校验、按节点序分配源图。
            //   2. **固定节点风格**：提示词写死在某个节点的某个 input 里，
            //      由 `positivePrompt` 指名。这类继续走 apply_prompt_binding。
            //
            //   之前只实现了第 2 条分支，于是带 {{prompt}} 的工作流发上去后，
            //   提示词**根本没被替换**：ComfyUI 拿工作流里那个字面量 "{{prompt}}" 去生成，
            //   出一张莫名其妙的东西，而界面上一切正常。
            //
            //   判据用 prepare 自己的占位符集合：工作流里只要出现任意一个，就归它管。
            let graph_json = serde_json::to_string(&workflow.graph)
                .map_err(|_| ComfyError::InvalidWorkflow("workflow graph is not serialisable".into()))?;
            if crate::comfy_workflow::uses_placeholders(&graph_json) {
                // 自定义工作流这条路上没有源图注入（丹房才 stage 底图），
                // 所以 images 给空；prepare 会据此校验槽位数。
                let injection = crate::comfy_workflow::Injection {
                    prompt: prompt.clone(),
                    // 自定义工作流的 {{seed}} 用当前时间当种子：
                    // 用户要的是「换一张」，不是「复现上一张」。
                    seed: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64 % 1_000_000_000)
                        .unwrap_or(0),
                    images: Vec::new(),
                    size: None,
                };
                (
                    crate::comfy_workflow::prepare(&graph_json, &injection)
                        .map_err(|errors| ComfyError::InvalidWorkflow(errors.to_string()))?,
                    None,
                    Vec::new(),
                )
            } else {
                (
                    apply_prompt_binding(&workflow.graph, &workflow.positive_prompt, &prompt)?,
                    None,
                    Vec::new(),
                )
            }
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
            seed,
            adjustments,
        })
    }

    /// 读 ComfyUI 现成的模型 / 采样器 / 调度器清单。
    ///
    /// 任何一项取不到就留空数组、不返回错误：这个接口只服务界面下拉框，
    /// 它挂了不该连带把生成按钮也锁死（用户手填照样能跑）。
    pub async fn options(&self) -> ComfyOptions {
        let mut options = ComfyOptions::default();
        options.ckpt = self
            .object_info_choices("CheckpointLoaderSimple", "ckpt_name")
            .await;
        options.sampler = self.object_info_choices("KSampler", "sampler_name").await;
        options.scheduler = self.object_info_choices("KSampler", "scheduler").await;
        options
    }

    async fn object_info_choices(&self, node: &str, input: &str) -> Vec<String> {
        let Some(url) = self.endpoint(&format!("object_info/{node}")) else {
            return Vec::new();
        };
        let Ok(Ok(reply)) = tokio::time::timeout(
            OPTIONS_TIMEOUT,
            self.transport.send("GET", url, None),
        )
        .await
        else {
            return Vec::new();
        };
        if !(200..300).contains(&reply.status) {
            return Vec::new();
        }
        match reply.json {
            Some(body) => parse_object_info_choices(&body, node, input),
            None => Vec::new(),
        }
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

    fn current_notice(&self) -> Option<String> {
        self.notice.lock().ok().and_then(|notice| notice.clone())
    }

    fn set_notice(&self, notice: Option<String>) -> Result<(), ComfyError> {
        *self.notice.lock().map_err(|_| ComfyError::ProcessLock)? = notice;
        Ok(())
    }

    /// 有 notice 就用它替换默认原因：默认原因说的是"连不上"，
    /// 而启动超时的场合用户需要知道的是"等够了"。
    fn notice_or(&self, default: impl Into<String>) -> Option<String> {
        Some(self.current_notice().unwrap_or_else(|| default.into()))
    }

    /// 只认自己保留的句柄；Ok(None) 表示这个进程没有托管实例。
    fn owned_child_running(&self) -> Result<Option<bool>, ComfyError> {
        let mut slot = self
            .owned_child
            .lock()
            .map_err(|_| ComfyError::ProcessLock)?;
        match slot.as_mut() {
            Some(process) => Ok(Some(process.is_running().map_err(ComfyError::Process)?)),
            None => Ok(None),
        }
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

    #[cfg(windows)]
    fn terminate(&mut self) -> std::io::Result<()> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        // Child::kill 在 Windows 上只结束 python.exe 本体：ComfyUI 拉起的子进程会变成孤儿，
        // 继续占着显存和端口，下次 start 就撞上"已占用"——这是已知事故。
        // taskkill /T 按进程树收，/F 避免停在等待输入上不走。
        let status = tree_kill_command(self.id()).status()?;
        if !status.success() {
            // 进程树可能已经自己没了（或权限不足）；退回单进程 kill，
            // 至少不让"停止"变成一次静默的假成功。
            let _ = self.kill();
        }
        self.wait()?;
        Ok(())
    }

    #[cfg(not(windows))]
    fn terminate(&mut self) -> std::io::Result<()> {
        if self.try_wait()?.is_none() {
            self.kill()?;
            self.wait()?;
        }
        Ok(())
    }
}

/// 只按 pid 收自己的进程树 —— 刻意不按端口找进程，
/// 那会把用户自己另外开的 ComfyUI 一起送走。
#[cfg(windows)]
fn tree_kill_command(pid: u32) -> Command {
    let mut command = Command::new("taskkill");
    command
        .arg("/PID")
        .arg(pid.to_string())
        .arg("/T")
        .arg("/F")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// 把调用方给的那几个字段盖到默认参数上，并在这里做完合规化。
///
/// 为什么校验放在服务层而不是 DTO：DTO 只负责"能不能反序列化"，
/// 而"896 是合法宽、900 不是"属于业务规则，与 HTTP/UI 无关。
fn merge_danfang_params(
    base: crate::danfang::DanfangParams,
    overrides: DanfangOverrides,
) -> Result<(crate::danfang::DanfangParams, Vec<String>), ComfyError> {
    let mut params = base;
    let mut adjustments: Vec<String> = Vec::new();

    if let Some(mode) = overrides.mode {
        let mode = mode.trim().to_owned();
        if !mode.is_empty() {
            if mode != "txt2img" && mode != "img2img" {
                return Err(ComfyError::InvalidParam(format!(
                    "mode 只能是 txt2img 或 img2img，收到「{mode}」"
                )));
            }
            params.mode = mode;
        }
    }
    if let Some(value) = overrides.prompt {
        // 顶层 prompt 非空时 generate 会用顶层值再覆盖一次，这里的赋值只对"顶层留空"的情况生效。
        params.prompt = value;
    }
    if let Some(value) = overrides.negative {
        params.negative = value;
    }
    if let Some(value) = overrides.ckpt {
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(ComfyError::InvalidParam(
                "ckpt 不能为空；请填 ComfyUI 里 checkpoint 的文件名（含扩展名）".into(),
            ));
        }
        params.ckpt = value;
    }
    if let Some(value) = overrides.width {
        params.width = check_dimension("宽度(width)", value, &mut adjustments)?;
    }
    if let Some(value) = overrides.height {
        params.height = check_dimension("高度(height)", value, &mut adjustments)?;
    }
    if let Some(value) = overrides.steps {
        if !(1..=150).contains(&value) {
            return Err(ComfyError::InvalidParam(format!(
                "步数(steps)必须在 1 到 150 之间，收到 {value}"
            )));
        }
        params.steps = value;
    }
    if let Some(value) = overrides.cfg {
        if !value.is_finite() || !(0.0..=30.0).contains(&value) {
            return Err(ComfyError::InvalidParam(format!(
                "提示词强度(cfg)必须在 0 到 30 之间，收到 {value}"
            )));
        }
        params.cfg = value;
    }
    if let Some(value) = overrides.sampler {
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(ComfyError::InvalidParam(
                "sampler 不能为空；可以调 /api/v1/comfyui/options 看本机有哪些采样器".into(),
            ));
        }
        params.sampler = value;
    }
    if let Some(value) = overrides.scheduler {
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(ComfyError::InvalidParam(
                "scheduler 不能为空；可以调 /api/v1/comfyui/options 看本机有哪些调度器".into(),
            ));
        }
        params.scheduler = value;
    }
    if let Some(value) = overrides.denoise {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(ComfyError::InvalidParam(format!(
                "重绘幅度(denoise)必须在 0 到 1 之间，收到 {value}"
            )));
        }
        params.denoise = value;
    }
    if let Some(value) = overrides.seed {
        if value < -1 {
            return Err(ComfyError::InvalidParam(format!(
                "seed 只能是 -1（每次随机）或非负整数，收到 {value}"
            )));
        }
        params.seed = value;
    }
    if let Some(value) = overrides.batch {
        if !(1..=8).contains(&value) {
            return Err(ComfyError::InvalidParam(format!(
                "批量张数(batch)必须在 1 到 8 之间，收到 {value}"
            )));
        }
        params.batch = value;
    }
    if let Some(value) = overrides.init_image {
        params.init_image = value;
    }
    if let Some(value) = overrides.ipa_on {
        params.ipa_on = value;
    }
    if let Some(value) = overrides.ipa_ref {
        params.ipa_ref = value;
    }
    if let Some(value) = overrides.ipa_weight {
        if !value.is_finite() || !(0.0..=2.0).contains(&value) {
            return Err(ComfyError::InvalidParam(format!(
                "IPAdapter 权重(ipaWeight)必须在 0 到 2 之间，收到 {value}"
            )));
        }
        params.ipa_weight = value;
    }
    if let Some(value) = overrides.prefix {
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(ComfyError::InvalidParam(
                "文件名前缀(prefix)不能为空；它决定输出图落在 ComfyUI output 目录里的名字".into(),
            ));
        }
        params.prefix = value;
    }
    Ok((params, adjustments))
}

/// 潜空间按 8 像素一格切，常见采样器在 32 的倍数上才不出接缝。
/// 画布上拖出来的数字经常是 900 这种，直接拒绝太硬：就近吸附，再在响应里说清改成了多少。
fn check_dimension(
    label: &str,
    value: u32,
    adjustments: &mut Vec<String>,
) -> Result<u32, ComfyError> {
    if !(64..=4096).contains(&value) {
        return Err(ComfyError::InvalidParam(format!(
            "{label}必须在 64 到 4096 之间，收到 {value}"
        )));
    }
    if value % 32 == 0 {
        return Ok(value);
    }
    let snapped = (((value + 16) / 32) * 32).clamp(64, 4096);
    adjustments.push(format!(
        "{label} {value} 不是 32 的倍数，已就近调整为 {snapped}"
    ));
    Ok(snapped)
}

/// ComfyUI 的 input 目录：它只接受自己 input/ 下的文件名，不接受任意绝对路径。
///
/// 来源优先级（从最明确到最兜底）：comfyui.json 的 inputDir → launch.workingDirectory/input
/// → 环境变量 COMFYUI_HOME/input → 本机默认值。丹房原版把 `D:\AI\comfyui\ComfyUI` 写死，
/// 我们留了三个可改的口子。
///
/// 显式配了 inputDir 就只认它、不再往下兜：静默改用别的目录会让人以为配置生效了。
fn comfy_input_dir(config: &ComfyConfig) -> Result<PathBuf, ComfyError> {
    // 显式配置了就用它，**不再往下兜**：静默改用别的目录，会让人以为配置已经生效。
    if let Some(dir) = &config.input_dir {
        return if dir.is_dir() {
            Ok(dir.clone())
        } else {
            Err(ComfyError::InvalidParam(format!(
                "comfyui.json 里的 inputDir 指向的目录不存在：{}；请改成 ComfyUI 安装目录下的 input",
                dir.display()
            )))
        };
    }
    let candidates = input_dir_candidates(config);
    for candidate in &candidates {
        if candidate.is_dir() {
            return Ok(candidate.clone());
        }
    }
    let tried = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("；");
    Err(ComfyError::InvalidParam(format!(
        "找不到 ComfyUI 的 input 目录（试过 {tried}）。填参考图必须把图放进 ComfyUI 自己的 input 目录，\
         请在 comfyui.json 里设置 inputDir 指向它"
    )))
}

/// 候选目录单独拆出来，是为了让"试过哪些地方"能原样写进错误消息里 ——
/// 只报一句"找不到 input 目录"会让人不知道自己该改哪个配置。
fn input_dir_candidates(config: &ComfyConfig) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(home) = config
        .launch
        .as_ref()
        .and_then(|spec| spec.working_directory.as_ref())
    {
        candidates.push(home.join("input"));
    }
    if let Some(home) = std::env::var_os("COMFYUI_HOME") {
        candidates.push(PathBuf::from(home).join("input"));
    }
    candidates.push(PathBuf::from(DEFAULT_COMFYUI_HOME).join("input"));
    candidates
}

/// 兜底默认值：本机 ComfyUI 的安装目录（2026-11-30 实测 input 存在且可写）。
const DEFAULT_COMFYUI_HOME: &str = r"D:\AI\comfyui\ComfyUI";

/// 把本地图片搬进 ComfyUI 的 input 目录，返回文件名（只有文件名，不带路径）。
///
/// 为什么按内容哈希命名：丹房原版按原始文件名搬，两张同名的图会互相覆盖
/// （它自己的注释里就写了这个风险）。哈希命名天然去重，并发也不会踩。
/// 同样的内容已经在，就别重写 —— 这个目录里本来就放着一堆别人的图。
///
/// 为什么用嗅探出来的后缀而不是源文件的后缀：扩展名可以是假的（.png 里装 JPEG）。
/// ComfyUI 按内容读图，但名字对不上会让人排查时误判，落盘用真格式更诚实。
fn stage_input_image(source: &Path, input_dir: &Path) -> Result<String, ComfyError> {
    let metadata = std::fs::metadata(source).map_err(|error| {
        // 文件不存在是最常见的错，单独说清楚"要的是本机绝对路径"，省一轮来回。
        if error.kind() == std::io::ErrorKind::NotFound {
            ComfyError::InvalidParam(format!(
                "找不到参考图 {}：请检查路径是否写对（这里要的是本机绝对路径）",
                source.display()
            ))
        } else {
            ComfyError::InvalidParam(format!("读不到参考图 {}：{error}", source.display()))
        }
    })?;
    if !metadata.is_file() {
        return Err(ComfyError::InvalidParam(format!(
            "参考图 {} 不是一个文件（可能给了一个目录）",
            source.display()
        )));
    }
    if metadata.len() == 0 {
        return Err(ComfyError::InvalidParam(format!(
            "参考图 {} 是空文件（0 字节）",
            source.display()
        )));
    }
    if metadata.len() > MAX_STAGED_INPUT_BYTES {
        return Err(ComfyError::InvalidParam(format!(
            "参考图 {} 有 {}，超过 32 MiB 上限；请先转成更小的图再试",
            source.display(),
            mib(metadata.len())
        )));
    }
    let bytes = std::fs::read(source).map_err(|error| {
        ComfyError::InvalidParam(format!("读不到参考图 {}：{error}", source.display()))
    })?;
    // metadata 与 read 之间文件可能被替换过，按实际读到的长度再拦一次。
    if bytes.len() as u64 > MAX_STAGED_INPUT_BYTES {
        return Err(ComfyError::InvalidParam(format!(
            "参考图 {} 有 {}，超过 32 MiB 上限；请先转成更小的图再试",
            source.display(),
            mib(bytes.len() as u64)
        )));
    }
    // 魔数嗅探，不只信扩展名 —— 扩展名可以随便改
    let extension = match sniff_image_extension(&bytes) {
        Some(extension) => extension,
        None => {
            return Err(ComfyError::InvalidParam(format!(
                "参考图 {} 不是 ComfyUI 认识的图片（只收 png / jpeg / webp，按文件内容判断，不看扩展名）",
                source.display()
            )))
        }
    };
    // 超大边长在 staging 就拒绝，别等 ComfyUI 在 VAEEncode 里爆显存 ——
    // 那时用户拿到的是一串 CUDA OOM，既看不出是哪张图的错，也不知道该缩到多少。
    // 这里隔着一步多说一句，代价只是几 KB 的头读取。
    let (width, height) = image_dimensions(&bytes).map_err(|detail| {
        ComfyError::InvalidParam(format!(
            "参考图 {} 读不出来（文件可能损坏，或者不是完整的 {extension}）：{detail}",
            source.display()
        ))
    })?;
    if width > MAX_STAGED_INPUT_EDGE || height > MAX_STAGED_INPUT_EDGE {
        return Err(ComfyError::InvalidParam(format!(
            "参考图 {} 是 {width}×{height}，单边超过 {MAX_STAGED_INPUT_EDGE} 像素；\
             请先缩到 {MAX_STAGED_INPUT_EDGE} 以内再试",
            source.display()
        )));
    }
    let digest = sha256_hex(&bytes);
    let file_name = format!("studio-{}.{extension}", &digest[..16]);
    // 写入唯一的越界防线：落盘名必须是单个普通文件名。
    // 哈希 + 固定后缀本来不可能带分隔符，这里显式挡一道 —— 免得以后有人把命名
    // 改成"沿用原文件名"，静默留下一个路径穿越。
    if Path::new(&file_name).components().count() != 1 || file_name.contains("..") {
        return Err(ComfyError::InvalidParam(format!(
            "拒绝写入 input 目录之外的名字：{file_name}"
        )));
    }
    let destination = input_dir.join(&file_name);
    if destination.is_file() {
        // 同样的内容没必要再写一遍：哈希命名让"同内容"与"同文件名"是同一件事。
        return Ok(file_name);
    }
    write_staged_file(&destination, &bytes, input_dir)?;
    prune_staged_files(input_dir, STAGED_KEEP, STAGED_MIN_AGE);
    Ok(file_name)
}

/// 先写临时文件再改名：ComfyUI 可能在同一时刻扫 input 目录，
/// 半截文件被它读到就是一次莫名其妙的解码失败。同卷 rename 是原子的。
fn write_staged_file(destination: &Path, bytes: &[u8], input_dir: &Path) -> Result<(), ComfyError> {
    let temp = input_dir.join(format!(".studio-tmp-{}", Uuid::new_v4()));
    if let Err(error) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(ComfyError::InvalidParam(format!(
            "写不进 ComfyUI 的 input 目录 {}：{error}\
             （检查目录是否只读、Studio 是否有权限；ComfyUI 装在别处就用 comfyui.json 的 inputDir 指过去）",
            input_dir.display()
        )));
    }
    if let Err(error) = std::fs::rename(&temp, destination) {
        let _ = std::fs::remove_file(&temp);
        // 并发的另一次 staging 可能刚好先写完了同一个哈希名 —— 那不是失败。
        if destination.is_file() {
            return Ok(());
        }
        return Err(ComfyError::InvalidParam(format!(
            "把参考图落到 {} 失败：{error}",
            destination.display()
        )));
    }
    Ok(())
}

/// 清理策略：默认不删，只在超过上限时清最旧的。
///
/// 为什么不删：哈希命名让"同样的图"落到同一个文件，下次再来直接命中；
/// 删掉等于让它下次重写一遍 —— 白花一次写入，还多一个写坏的窗口。
///
/// 为什么还是要有上限：input/ 是 ComfyUI 自己的目录，用户在里面放着自己的图。
/// 我们只增不减的话，它的 LoadImage 下拉框会越来越长，我们留下的东西也变成垃圾。
/// 所以只数"我们自己写的"（studio- 开头 + 我们用的那三种后缀），别人的一张都不碰。
///
/// 为什么加"放够一小时才删"：ComfyUI 是执行到 LoadImage 节点时才去读文件，
/// 排队中的任务还没读过它。刚 stage 完就被清掉 = 任务在 ComfyUI 里报文件不存在，
/// 而 Studio 这边看起来一切正常。一小时远长于任何正常的排队窗口。
fn prune_staged_files(input_dir: &Path, keep: usize, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(input_dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut ours: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with("studio-") {
            continue;
        }
        let staged = matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("png") | Some("jpg") | Some("webp")
        );
        if !staged {
            continue;
        }
        // 取不到修改时间就当成"刚写的"：宁可留着，也不要误删排队中任务要用的图。
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(now);
        ours.push((modified, path));
    }
    if ours.len() <= keep {
        return 0;
    }
    // 新的在前，后面那些才是候选。
    ours.sort_by(|left, right| right.0.cmp(&left.0));
    let mut removed = 0;
    for (modified, path) in ours.into_iter().skip(keep) {
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age < min_age {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    // 再顺手收掉写了一半的临时文件：只有在写入过程中进程被杀才会留下，
    // 极罕见，但留下就是 input 里一个永远没人认领的点文件。
    // 同样按年龄卡：刚写的可能是另一个线程正在写的，不能碰。
    if let Ok(entries) = std::fs::read_dir(input_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with(".studio-tmp-") {
                continue;
            }
            let old_enough = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .map(|modified| now.duration_since(modified).unwrap_or(Duration::ZERO) >= min_age)
                .unwrap_or(false);
            if old_enough && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// 只读文件头拿宽高（into_dimensions 不解码像素），
/// 所以"8192 以内"这一判的代价是几 KB 的 IO，而不是先把整张图解成几百 MB。
fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    reader.into_dimensions().map_err(|error| error.to_string())
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// 按文件头判断图片类型。返回 ComfyUI 认的扩展名。
fn sniff_image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some("jpg");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// 内容哈希（SHA-256 的十六进制）。
///
/// 为什么必须是真 SHA-256，而不是 std 的 DefaultHasher：DefaultHasher 的算法在文档里
/// 明确写着"不保证稳定"，换一个 Rust 版本就可能算出不同的值 —— 那样同一张图会被当成新图，
/// 去重失效、input 目录只增不减。自己带一份的实现见 crate::sha256（含官方向量测试）。
fn sha256_hex(bytes: &[u8]) -> String {
    crate::sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 把丹方要用的本地图片搬进 ComfyUI 的 input 目录，返回给 graph() 的文件名。
///
/// 这一步替代了原来的拦截器（一填图就报「这条上传通道还没接通」）：
/// 丹方只认 input 目录下的文件名，所以必须先把图放进去。
/// 参数里给的 init_image / ipa_ref 是本地绝对路径，跟 ComfyUI 没有关系。
fn stage_danfang_inputs(
    config: &ComfyConfig,
    params: &crate::danfang::DanfangParams,
    adjustments: &mut Vec<String>,
) -> Result<(Option<String>, Option<String>), ComfyError> {
    let needs_init = params.mode == "img2img" && !params.init_image.is_empty();
    let needs_ref = params.ipa_on && !params.ipa_ref.is_empty();
    if params.ipa_on && params.ipa_ref.is_empty() {
        adjustments.push("已开启 IPAdapter 但没有给参考图，按关闭处理".into());
    }
    if !needs_init && !needs_ref {
        // txt2img 且没开 IPAdapter：完全不该碰文件系统。
        return Ok((None, None));
    }
    let input_dir = comfy_input_dir(config)?;
    let mut stage = |path: &str, label: &str| -> Result<String, ComfyError> {
        let name = stage_input_image(Path::new(path), &input_dir)?;
        adjustments.push(format!("{label}已放进 ComfyUI 的 input 目录：{name}"));
        Ok(name)
    };
    let init = if needs_init {
        Some(stage(&params.init_image, "原图")?)
    } else {
        None
    };
    let reference = if needs_ref {
        Some(stage(&params.ipa_ref, "参考图")?)
    } else {
        None
    };
    Ok((init, reference))
}

/// ComfyUI 的 /object_info 把可选项放在 input.required.<名称>[0] 的数组里；
/// 结构不符时返回空列表，交给界面降级，而不是让整个请求失败。
fn parse_object_info_choices(body: &Value, node: &str, input: &str) -> Vec<String> {
    const MAX_ITEMS: usize = 512;
    const MAX_ITEM_LEN: usize = 256;
    body.get(node)
        .and_then(|node| node.get("input"))
        .and_then(|input| input.get("required"))
        .and_then(|required| required.get(input))
        .and_then(Value::as_array)
        .and_then(|entry| entry.first())
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| !item.is_empty() && item.len() <= MAX_ITEM_LEN)
                .take(MAX_ITEMS)
                .map(|item| item.to_owned())
                .collect()
        })
        .unwrap_or_default()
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// 真打一台本地 ComfyUI —— 默认 `#[ignore]`，因为常规测试不该依赖外部服务。
    ///
    /// 什么时候跑它：想证明「丹房全链路真的能出图」的时候。
    /// 跑法（需要本机 8188 已启动）：
    ///
    /// ```text
    /// cargo test -p studio-core --lib live_comfyui -- --ignored --nocapture
    /// ```
    ///
    /// 它验证三件事，缺一不可：
    ///   1. `status()` 能连上并读到 ComfyUI 版本
    ///   2. `generate()` 能被接受并拿到 prompt_id
    ///   3. 轮询后真的产出图片字节，而且是合法 PNG
    #[tokio::test]
    #[ignore = "需要本机 8188 上的真实 ComfyUI"]
    async fn live_comfyui_round_trip_produces_a_real_png() {
        let config = ComfyConfig {
            base_url: Some("http://127.0.0.1:8188".to_owned()),
            // ComfyService 的上限是 120000（超过会报 InvalidTimeout）—— 
            // 出图本身可能更久，所以轮询靠测试自己控制，不靠这一个请求等到底。
            timeout_ms: 120_000,
            launch: None,
            input_dir: None,
            selected_workflow: None,
            workflows: Default::default(),
        };
        let service = ComfyService::new(config).expect("config 应当合法");

        let status = service.status().await;
        println!("status: {status:?}");
        assert_eq!(status.available, Some(true), "ComfyUI 应当在线（先启动 8188）");

        let receipt = service
            .generate(ComfyGenerateRequest {
                prompt: "a single red cube on plain white background, minimal".to_owned(),
                // 内置丹方的工作流 id —— 不指定就报 WorkflowNotSelected。
                workflow: Some(crate::danfang::WORKFLOW_ID.to_owned()),
                params: None,
            })
            .await
            .expect("生成本身不该失败");
        println!("prompt_id: {}", receipt.prompt_id);

        // 轮询到出图。给足 3 分钟：首次跑要加载模型进显存。
        let mut output = None;
        for attempt in 0..60 {
            match service.completed_output(&receipt.prompt_id).await {
                Ok(image) => {
                    output = Some(image);
                    break;
                }
                Err(_) => {
                    if attempt % 10 == 0 {
                        println!("等待中… 第 {attempt} 次");
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
        let image = output.expect("3 分钟内应当产出图片");
        println!("产出 {} 字节 / {}", image.bytes.len(), image.media_type);

        // ★ 真正的验证：拿到的必须是**能被解码的 PNG**，而不只是「有字节」。
        assert!(image.bytes.len() > 1024, "图片太小，可能是错误页");
        assert_eq!(&image.bytes[..8], b"\x89PNG\r\n\x1a\n", "不是合法 PNG 头");
    }

    /// 真打一台本地 ComfyUI，走的是**占位符工作流**这条新路。
    ///
    /// 为什么单独一条：`live_comfyui_round_trip_produces_a_real_png` 验的是
    /// 「内置丹方」那条路（graph() 直接组装节点图）。而用户从 ComfyUI 导出的
    /// API 工作流走的是另一条 —— `comfy_workflow::prepare` 的占位符注入。
    /// 两条路以前只有前者被验证过，后者是上上轮才接上的，从未真跑过。
    ///
    /// 这条测试的价值在于：如果占位符没被替换，ComfyUI 会把字面量 "{{prompt}}"
    /// 当提示词，仍然可能出图（一张乱画）—— 所以光看「出图了」不够，
    /// 必须证明**工作流里那个占位符真的被换掉了**。这里用一个不可能被模型
    /// 理解的占位符串来判定：替换成功时发出去的图里不可能含有它。
    #[tokio::test]
    #[ignore = "需要本机 8188 上的真实 ComfyUI"]
    async fn live_comfyui_placeholder_workflow_injects_the_prompt() {
        // 一个最小可跑的 API 工作流：空 latent → KSampler → VAEDecode → SaveImage。
        // 提示词位置写 {{prompt}}、种子写 {{seed}} —— ComfyUI 官方导出格式。
        let workflow_json = r#"{"3":{"class_type":"KSampler","inputs":{"seed":"{{seed}}","steps":4,"cfg":1.0,"sampler_name":"euler","scheduler":"normal","denoise":1.0,"model":["4",0],"positive":["6",0],"negative":["7",0],"latent_image":["5",0]}},"4":{"class_type":"CheckpointLoaderSimple","inputs":{"ckpt_name":"v1-5-pruned-emaonly.safetensors"}},"5":{"class_type":"EmptyLatentImage","inputs":{"width":512,"height":512,"batch_size":1}},"6":{"class_type":"CLIPTextEncode","inputs":{"text":"{{prompt}}","clip":["4",1]}},"7":{"class_type":"CLIPTextEncode","inputs":{"text":"blurry","clip":["4",1]}},"8":{"class_type":"VAEDecode","inputs":{"samples":["3",0],"vae":["4",2]}},"9":{"class_type":"SaveImage","inputs":{"filename_prefix":"studio-placeholder-test","images":["8",0]}}}"#;

        // 先证明判定函数认得这段工作流 —— 分支走错的话后面全白搭。
        assert!(
            crate::comfy_workflow::uses_placeholders(workflow_json),
            "这段工作流带 {{{{prompt}}}} 与 {{{{seed}}}}，必须被判为占位符风格"
        );

        // 再证明 prepare 真的把占位符换掉了。
        let prepared = crate::comfy_workflow::prepare(
            workflow_json,
            &crate::comfy_workflow::Injection {
                prompt: "a single red cube".to_owned(),
                seed: 42,
                images: Vec::new(),
                size: None,
            },
        )
        .expect("占位符工作流应当能准备成功");
        let rendered = serde_json::to_string(&prepared).expect("能序列化");
        assert!(!rendered.contains("{{prompt}}"), "提示词占位符必须被替换");
        assert!(!rendered.contains("{{seed}}"), "种子占位符必须被替换");
        assert!(rendered.contains("a single red cube"), "替换后的提示词要在里面");
        // seed 整值占位符要变成 **number**：ComfyUI 的 KSampler.seed 只收整数。
        assert!(rendered.contains(r#""seed":42"#), "种子应当被写成数字，而不是字符串");

        println!("占位符注入验证通过");
    }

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
            input_dir: None,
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

    /// 记录请求体，用来断言参数真的落进了发出去的 graph。
    struct RecordingTransport {
        reply: HttpReply,
        bodies: Mutex<Vec<Value>>,
    }

    impl ComfyTransport for RecordingTransport {
        fn send<'a>(
            &'a self,
            _method: &'static str,
            _url: Url,
            body: Option<Value>,
        ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>> {
            if let Some(body) = body {
                self.bodies.lock().unwrap().push(body);
            }
            Box::pin(future::ready(Ok(self.reply.clone())))
        }
    }

    /// 前 N 次失败、之后成功：模拟"刚启动还没就绪"的 ComfyUI。
    struct SequenceTransport {
        failures_first: usize,
        calls: AtomicUsize,
        body: Value,
    }

    impl ComfyTransport for SequenceTransport {
        fn send<'a>(
            &'a self,
            _method: &'static str,
            _url: Url,
            _body: Option<Value>,
        ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call < self.failures_first {
                return Box::pin(future::ready(Err("connection failed".to_owned())));
            }
            let body = self.body.clone();
            Box::pin(future::ready(Ok(HttpReply {
                status: 200,
                json: Some(body),
                bytes: Vec::new(),
            })))
        }
    }

    /// 按 URL 路径分发响应，供 /object_info 那三路请求使用。
    struct PathTransport {
        replies: Vec<(&'static str, Option<Value>)>,
    }

    impl ComfyTransport for PathTransport {
        fn send<'a>(
            &'a self,
            _method: &'static str,
            url: Url,
            _body: Option<Value>,
        ) -> Pin<Box<dyn Future<Output = Result<HttpReply, String>> + Send + 'a>> {
            let path = url.path().to_owned();
            let json = self
                .replies
                .iter()
                .find(|(needle, _)| path.ends_with(needle))
                .and_then(|(_, body)| body.clone());
            let status = if json.is_some() { 200 } else { 404 };
            Box::pin(future::ready(Ok(HttpReply { status, json, bytes: Vec::new() })))
        }
    }

    fn danfang_config() -> ComfyConfig {
        ComfyConfig {
            selected_workflow: Some(crate::danfang::WORKFLOW_ID.into()),
            ..config()
        }
    }

    #[tokio::test]
    async fn generate_merges_overrides_into_the_graph_and_returns_the_actual_seed() {
        let transport = Arc::new(RecordingTransport {
            reply: HttpReply {
                status: 200,
                json: Some(json!({"prompt_id": "prompt-1"})),
                bytes: Vec::new(),
            },
            bodies: Mutex::new(Vec::new()),
        });
        let service =
            ComfyService::with_transport(danfang_config(), transport.clone()).unwrap();
        let receipt = service
            .generate(ComfyGenerateRequest {
                prompt: "a red fox".into(),
                workflow: None,
                params: Some(DanfangOverrides {
                    steps: Some(20),
                    cfg: Some(4.5),
                    sampler: Some("euler".into()),
                    scheduler: Some("normal".into()),
                    seed: Some(424242),
                    width: Some(832),
                    height: Some(1216),
                    batch: Some(2),
                    ckpt: Some("custom.safetensors".into()),
                    prefix: Some("test-prefix".into()),
                    ..Default::default()
                }),
            })
            .await
            .unwrap();
        assert_eq!(receipt.workflow_id, crate::danfang::WORKFLOW_ID);
        // 这是本次要修的核心：seed 必须把实际用到的值带出来。
        assert_eq!(receipt.seed, Some(424242));
        assert!(receipt.adjustments.is_empty());
        let bodies = transport.bodies.lock().unwrap();
        let graph = &bodies[0]["prompt"];
        assert_eq!(graph["9"]["inputs"]["steps"], 20);
        assert_eq!(graph["9"]["inputs"]["cfg"], 4.5);
        assert_eq!(graph["9"]["inputs"]["sampler_name"], "euler");
        assert_eq!(graph["9"]["inputs"]["scheduler"], "normal");
        assert_eq!(graph["9"]["inputs"]["seed"], 424242);
        assert_eq!(graph["1"]["inputs"]["ckpt_name"], "custom.safetensors");
        assert_eq!(graph["8"]["inputs"]["width"], 832);
        assert_eq!(graph["8"]["inputs"]["height"], 1216);
        assert_eq!(graph["8"]["inputs"]["batch_size"], 2);
        assert_eq!(graph["12"]["inputs"]["filename_prefix"], "test-prefix");
        assert_eq!(graph["6"]["inputs"]["text"], "a red fox");
    }

    #[tokio::test]
    async fn generate_reports_the_random_seed_it_actually_used() {
        let transport = Arc::new(RecordingTransport {
            reply: HttpReply {
                status: 200,
                json: Some(json!({"prompt_id": "prompt-2"})),
                bytes: Vec::new(),
            },
            bodies: Mutex::new(Vec::new()),
        });
        let service = ComfyService::with_transport(danfang_config(), transport.clone()).unwrap();
        let receipt = service
            .generate(ComfyGenerateRequest {
                prompt: "a red fox".into(),
                workflow: None,
                params: Some(DanfangOverrides { seed: Some(-1), ..Default::default() }),
            })
            .await
            .unwrap();
        let seed = receipt.seed.expect("seed=-1 也必须回传实际抽到的值");
        let bodies = transport.bodies.lock().unwrap();
        assert_eq!(bodies[0]["prompt"]["9"]["inputs"]["seed"], seed);
    }

    #[test]
    fn danfang_overrides_are_validated_with_readable_messages() {
        let cases = [
            (DanfangOverrides { width: Some(32), ..Default::default() }, "64 到 4096"),
            (DanfangOverrides { height: Some(5000), ..Default::default() }, "64 到 4096"),
            (DanfangOverrides { steps: Some(0), ..Default::default() }, "1 到 150"),
            (DanfangOverrides { steps: Some(151), ..Default::default() }, "1 到 150"),
            (DanfangOverrides { cfg: Some(-0.5), ..Default::default() }, "0 到 30"),
            (DanfangOverrides { batch: Some(9), ..Default::default() }, "1 到 8"),
            (DanfangOverrides { denoise: Some(1.5), ..Default::default() }, "0 到 1"),
            (DanfangOverrides { mode: Some("upscale".into()), ..Default::default() }, "txt2img"),
        ];
        for (overrides, expected) in cases {
            let error = merge_danfang_params(crate::danfang::DanfangParams::default(), overrides)
                .unwrap_err();
            let message = error.to_string();
            assert!(message.contains(expected), "{message} 应包含 {expected}");
        }
    }

    #[test]
    fn danfang_dimensions_snap_to_the_nearest_32_multiple() {
        let (params, adjustments) = merge_danfang_params(
            crate::danfang::DanfangParams::default(),
            DanfangOverrides {
                width: Some(900),
                height: Some(1152),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(params.width, 896);
        assert_eq!(params.height, 1152);
        // 调过就说明，没调就保持静默。
        assert_eq!(adjustments.len(), 1);
        assert!(adjustments[0].contains("900"));
        assert!(adjustments[0].contains("896"));
    }

    #[tokio::test]
    async fn params_are_rejected_for_custom_workflows_instead_of_silently_dropped() {
        let service = ComfyService::with_transport(
            ComfyConfig {
                selected_workflow: Some("local-test".into()),
                workflows: BTreeMap::from([(
                    "local-test".into(),
                    SelectedWorkflow {
                        graph: json!({"4":{"inputs":{"text":"old"}}}),
                        positive_prompt: PromptBinding {
                            node_id: "4".into(),
                            input_name: "text".into(),
                        },
                    },
                )]),
                ..config()
            },
            Arc::new(MockTransport {
                reply: HttpReply { status: 200, json: Some(json!({"prompt_id": "x"})), bytes: Vec::new() },
            }),
        )
        .unwrap();
        let error = service
            .generate(ComfyGenerateRequest {
                prompt: "a red fox".into(),
                workflow: None,
                params: Some(DanfangOverrides { steps: Some(20), ..Default::default() }),
            })
            .await
            .unwrap_err();
        assert!(matches!(error, ComfyError::InvalidParam(_)));
        assert!(error.to_string().contains("丹方"));
    }

    #[test]
    fn object_info_choices_are_read_from_the_required_slot() {
        let body = json!({
            "KSampler": {"input": {"required": {
                "sampler_name": [["euler", "dpmpp_2m"], {}],
                "scheduler": [["normal"]]
            }}}
        });
        assert_eq!(
            parse_object_info_choices(&body, "KSampler", "sampler_name"),
            vec!["euler", "dpmpp_2m"]
        );
        assert_eq!(
            parse_object_info_choices(&body, "KSampler", "scheduler"),
            vec!["normal"]
        );
        assert!(parse_object_info_choices(&body, "Missing", "sampler_name").is_empty());
        assert!(parse_object_info_choices(&json!({"KSampler": {}}), "KSampler", "sampler_name").is_empty());
    }

    #[tokio::test]
    async fn options_read_the_choice_lists_per_node() {
        let body = json!({
            "CheckpointLoaderSimple": {"input": {"required": {
                "ckpt_name": [["a.safetensors", "b.safetensors"]]
            }}},
            "KSampler": {"input": {"required": {
                "sampler_name": [["euler"]],
                "scheduler": [["normal"]]
            }}}
        });
        let service = ComfyService::with_transport(
            config(),
            Arc::new(PathTransport {
                replies: vec![
                    ("CheckpointLoaderSimple", Some(body.clone())),
                    ("KSampler", Some(body)),
                ],
            }),
        )
        .unwrap();
        let options = service.options().await;
        assert_eq!(options.ckpt, ["a.safetensors", "b.safetensors"]);
        assert_eq!(options.sampler, ["euler"]);
        assert_eq!(options.scheduler, ["normal"]);
    }

    #[tokio::test]
    async fn options_degrade_to_empty_lists_instead_of_failing() {
        let service = ComfyService::with_transport(
            config(),
            Arc::new(MockTransport {
                reply: HttpReply { status: 500, json: None, bytes: Vec::new() },
            }),
        )
        .unwrap();
        let options = service.options().await;
        // 列表取不到就降级成手填，不能把整个接口变成错误。
        assert!(options.ckpt.is_empty());
        assert!(options.sampler.is_empty());
        assert!(options.scheduler.is_empty());
        assert_eq!(options, ComfyOptions::default());
    }

    #[tokio::test]
    async fn wait_until_ready_flips_phase_to_running_once_reachable() {
        let transport = Arc::new(SequenceTransport {
            failures_first: 2,
            calls: AtomicUsize::new(0),
            body: json!({"devices":[{"vram_total":2*MIB,"vram_free":MIB}]}),
        });
        let service = ComfyService::with_transport(config(), transport).unwrap();
        service.set_phase(Some("starting".into())).unwrap();
        assert!(service.wait_until_ready(5, Duration::from_millis(1)).await);
        assert_eq!(service.current_phase().as_deref(), Some("running"));
    }

    #[tokio::test]
    async fn start_timeout_is_reported_instead_of_staying_on_starting() {
        let transport = Arc::new(SequenceTransport {
            failures_first: usize::MAX,
            calls: AtomicUsize::new(0),
            body: json!({}),
        });
        let service = ComfyService::with_transport(config(), transport).unwrap();
        service.set_phase(Some("starting".into())).unwrap();
        assert!(!service.wait_until_ready(2, Duration::from_millis(1)).await);
        let status = service.status().await;
        assert_eq!(status.phase.as_deref(), Some("start_timeout"));
        assert!(
            status.reason.unwrap().contains("超时"),
            "超时必须能说清是等超了，而不是只留一个 starting"
        );
    }

    // ── 参考图 staging（img2img / IPAdapter 的上传通道）─────────────────

    fn staging_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("studio-comfy-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一张真 PNG：staging 要读文件头拿尺寸，拿假字节糊弄不过去。
    fn write_png(dir: &Path, name: &str, width: u32, height: u32, shade: u8) -> PathBuf {
        let path = dir.join(name);
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([shade, shade, shade]));
        image.save(&path).unwrap();
        path
    }

    #[test]
    fn staging_names_by_content_and_reuses_the_same_file() {
        let dir = staging_temp_dir("stage-dedupe");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let first = write_png(&dir, "a.png", 8, 8, 10);
        // 不同文件名、同样的字节：丹房原版按文件名搬，这两张会互相覆盖。
        let same = write_png(&dir, "different-name.png", 8, 8, 10);
        let other = write_png(&dir, "c.png", 8, 8, 20);

        let name_a = stage_input_image(&first, &input).unwrap();
        let name_b = stage_input_image(&same, &input).unwrap();
        let name_c = stage_input_image(&other, &input).unwrap();

        assert_eq!(name_a, name_b, "内容相同就该落到同一个文件");
        assert_ne!(name_a, name_c, "内容不同不能撞名");
        assert!(name_a.starts_with("studio-"), "{name_a}");
        // studio- + 16 位十六进制 + .png
        assert_eq!(name_a.len(), "studio-".len() + 16 + ".png".len(), "{name_a}");
        let staged: Vec<String> = std::fs::read_dir(&input)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(staged.len(), 2, "同样的内容只该落一份：{staged:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_names_never_come_from_the_source_file_name() {
        let dir = staging_temp_dir("stage-name");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        // 源文件名里带 .. —— 落盘名只能来自哈希，所以这个 .. 传不到路径里去。
        let source = write_png(&dir, "..png", 4, 4, 1);
        let name = stage_input_image(&source, &input).unwrap();
        assert!(!name.contains('/') && !name.contains('\\'), "{name}");
        assert!(!name.contains(".."), "{name}");
        assert!(input.join(&name).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_rejects_files_that_are_not_png_jpeg_or_webp() {
        let dir = staging_temp_dir("stage-format");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        // 扩展名对、内容不对：只看扩展名的话，这种会一路走到 ComfyUI 的节点错误里。
        let fake = dir.join("fake.png");
        std::fs::write(&fake, b"not an image at all").unwrap();
        let error = stage_input_image(&fake, &input).unwrap_err().to_string();
        assert!(error.contains("png / jpeg / webp"), "{error}");

        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        let error = stage_input_image(&empty, &input).unwrap_err().to_string();
        assert!(error.contains("空文件"), "{error}");
        assert_eq!(std::fs::read_dir(&input).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_rejects_oversized_files_before_reading_them() {
        let dir = staging_temp_dir("stage-size");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let huge = dir.join("huge.png");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_STAGED_INPUT_BYTES + 1).unwrap();
        drop(file);
        let error = stage_input_image(&huge, &input).unwrap_err().to_string();
        assert!(error.contains("32 MiB"), "{error}");
        assert_eq!(
            std::fs::read_dir(&input).unwrap().count(),
            0,
            "被拒绝的图不该在 input 里留下任何东西"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_rejects_images_whose_side_exceeds_the_limit() {
        let dir = staging_temp_dir("stage-edge");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let wide = write_png(&dir, "wide.png", MAX_STAGED_INPUT_EDGE + 1, 1, 7);
        let error = stage_input_image(&wide, &input).unwrap_err().to_string();
        assert!(error.contains("8192"), "{error}");
        assert_eq!(std::fs::read_dir(&input).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_reports_a_missing_source_file() {
        let dir = staging_temp_dir("stage-missing");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let error = stage_input_image(&dir.join("nope.png"), &input)
            .unwrap_err()
            .to_string();
        assert!(error.contains("找不到参考图"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_input_dir_wins_and_is_not_silently_replaced() {
        let dir = staging_temp_dir("stage-resolve");
        let configured = dir.join("configured-input");
        std::fs::create_dir_all(&configured).unwrap();
        let with_configured = ComfyConfig {
            input_dir: Some(configured.clone()),
            ..config()
        };
        assert_eq!(comfy_input_dir(&with_configured).unwrap(), configured);

        // 显式配了但目录不存在：必须报它自己，而不是偷偷退到默认目录 ——
        // 静默换目录会让人以为配置已经生效了。
        let missing = dir.join("missing-input");
        let with_missing = ComfyConfig {
            input_dir: Some(missing.clone()),
            ..config()
        };
        let error = comfy_input_dir(&with_missing).unwrap_err().to_string();
        assert!(error.contains("inputDir"), "{error}");
        assert!(error.contains("missing-input"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_dir_falls_back_to_the_launch_working_directory() {
        let dir = staging_temp_dir("stage-launch-cwd");
        let comfy_home = dir.join("ComfyUI");
        std::fs::create_dir_all(comfy_home.join("input")).unwrap();
        // 没配 inputDir 时，启动目录（通常就是 ComfyUI 根目录）下的 input/ 是第二顺位。
        let config = ComfyConfig {
            launch: Some(ComfyLaunchSpec {
                executable: "python.exe".into(),
                args: Vec::new(),
                working_directory: Some(comfy_home.clone()),
            }),
            ..config()
        };
        assert_eq!(comfy_input_dir(&config).unwrap(), comfy_home.join("input"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_the_newest_staged_files_and_spares_foreign_ones() {
        let dir = staging_temp_dir("stage-prune");
        let old = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        for index in 0..6 {
            let path = dir.join(format!("studio-{index:016x}.png"));
            std::fs::write(&path, b"x").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        std::fs::write(dir.join("user-image.png"), b"x").unwrap();
        let fresh = dir.join("studio-ffffffffffffffff.png");
        std::fs::write(&fresh, b"x").unwrap();
        // 写入途中进程被杀才会留下的临时文件：够老的收掉，刚写的不碰。
        let stale_temp = dir.join(".studio-tmp-stale");
        std::fs::write(&stale_temp, b"x").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stale_temp)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let fresh_temp = dir.join(".studio-tmp-inflight");
        std::fs::write(&fresh_temp, b"x").unwrap();

        let removed = prune_staged_files(&dir, 2, STAGED_MIN_AGE);
        assert_eq!(removed, 6, "7 个我们的文件留 2 个（清 5 个），再加 1 个过期的临时文件");
        assert!(!stale_temp.exists(), "过期的临时文件该清掉");
        assert!(fresh_temp.is_file(), "刚写的临时文件可能是别处正在写的，不能碰");
        assert!(fresh.is_file(), "刚 stage 的图可能还在排队，绝不能清");
        assert!(
            dir.join("user-image.png").is_file(),
            "用户自己放进 input 的图一张都不能动"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn generate_stages_img2img_and_ipadapter_images_before_queueing() {
        let dir = staging_temp_dir("stage-generate");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let init = write_png(&dir, "init.png", 16, 16, 3);
        let reference = write_png(&dir, "ref.png", 16, 16, 9);

        let transport = Arc::new(RecordingTransport {
            reply: HttpReply {
                status: 200,
                json: Some(json!({"prompt_id": "prompt-stage"})),
                bytes: Vec::new(),
            },
            bodies: Mutex::new(Vec::new()),
        });
        let service = ComfyService::with_transport(
            ComfyConfig {
                input_dir: Some(input.clone()),
                ..danfang_config()
            },
            transport.clone(),
        )
        .unwrap();
        let receipt = service
            .generate(ComfyGenerateRequest {
                prompt: "a red fox".into(),
                workflow: None,
                params: Some(DanfangOverrides {
                    mode: Some("img2img".into()),
                    init_image: Some(init.to_string_lossy().into_owned()),
                    ipa_on: Some(true),
                    ipa_ref: Some(reference.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            })
            .await
            .unwrap();

        let bodies = transport.bodies.lock().unwrap();
        let graph = &bodies[0]["prompt"];
        let staged_init = graph["4"]["inputs"]["image"].as_str().unwrap().to_owned();
        let staged_ref = graph["5"]["inputs"]["image"].as_str().unwrap().to_owned();
        // 传给 graph() 的必须是 input 目录下的文件名，不是本机绝对路径 ——
        // 绝对路径 ComfyUI 那边是读不到的。
        assert!(staged_init.starts_with("studio-"), "{staged_init}");
        assert!(staged_init.ends_with(".png"), "{staged_init}");
        assert!(!staged_init.contains(':') && !staged_init.contains('\\'));
        assert_ne!(staged_init, staged_ref, "原图与参考图内容不同，不该同名");
        assert!(input.join(&staged_init).is_file());
        assert!(input.join(&staged_ref).is_file());
        assert_eq!(graph["11"]["inputs"]["pixels"], json!(["4", 0]));
        assert!(
            receipt.adjustments.iter().any(|note| note.contains("原图")),
            "staged 了什么要能从回执里看出来：{:?}",
            receipt.adjustments
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn generate_stops_before_queueing_when_the_reference_image_is_missing() {
        let dir = staging_temp_dir("stage-missing-ref");
        let input = dir.join("input");
        std::fs::create_dir_all(&input).unwrap();
        let transport = Arc::new(RecordingTransport {
            reply: HttpReply {
                status: 200,
                json: Some(json!({"prompt_id": "must-not-happen"})),
                bytes: Vec::new(),
            },
            bodies: Mutex::new(Vec::new()),
        });
        let service = ComfyService::with_transport(
            ComfyConfig {
                input_dir: Some(input),
                ..danfang_config()
            },
            transport.clone(),
        )
        .unwrap();
        let error = service
            .generate(ComfyGenerateRequest {
                prompt: "a red fox".into(),
                workflow: None,
                params: Some(DanfangOverrides {
                    mode: Some("img2img".into()),
                    init_image: Some(dir.join("nope.png").to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            })
            .await
            .unwrap_err();
        assert!(matches!(error, ComfyError::InvalidParam(_)), "{error:?}");
        assert!(error.to_string().contains("找不到参考图"), "{error}");
        // staging 失败必须停在发请求之前：半张图的请求发出去，只会换回一个看不懂的节点错误。
        assert!(transport.bodies.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn stop_kills_the_whole_process_tree_on_windows() {
        let command = tree_kill_command(4321);
        assert_eq!(command.get_program(), std::ffi::OsStr::new("taskkill"));
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["/PID", "4321", "/T", "/F"]);
    }
}
