//! 云端 AI 视频生成适配器（Submit → Poll → Stream Download 三阶段异步管线）。
//!
//! 统一封装 7 种主流云端视频生成协议：
//! - `OpenAiVideos`：OpenAI `/videos` 提交 + `/videos/{id}` 轮询 + `/videos/{id}/content` 或外链下载
//! - `CompatVideoGenerations`：中转站 `/video/generations`（同时支持同步直出与异步任务轮询）
//! - `GoogleVeo`：Gemini `:predictLongRunning` + LRO operations 轮询（`x-goog-api-key`）
//! - `Kling`：可灵 `/videos/text2video` 与 `/videos/image2video` 异步任务
//! - `Runway`：Runway `/text_to_video` 与 `/image_to_video` + `/tasks/{id}` 轮询
//! - `DashScopeVideo`：阿里云百炼 `/services/aigc/video-generation/video-synthesis`（`X-DashScope-Async: enable`）+ `/tasks/{id}`
//! - `SeedanceArk`：火山引擎方舟 `/contents/generations/tasks` 异步任务
//!
//! 安全与计费红线：
//! 1. 阶段 1（Submit）绝不盲目自动重试，防止昂贵的视频生成任务被重复提交扣费；
//! 2. 所有外部下载 URL 默认经由 `ssrf_download::download_public_media_to_file` 做 SSRF 校验、DNS 钉扎与流式落盘，
//!    跨源下载绝不携带 API Key；
//! 3. 所有上游错误透传前均经 `redact::redact_secrets` 脱敏。

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;
use studio_api::{ApiError, ApiErrorCode, Provider, VideoGenerateRequest, VideoProtocol};
use thiserror::Error;

use crate::redact::redact_secrets;
use crate::ssrf_download::{
    self, DownloadError, DownloadOptions, DownloadedMediaFile, MAX_MEDIA_BYTES,
    MAX_MEDIA_TIMEOUT_MS, sniff_media_mime, stream_response_to_file,
};

/// 单次 JSON API（提交或轮询）响应体读取上限：4 MiB（足够容下带内联信息的响应，又防 OOM）。
/// 对内联 base64 视频的场景放宽到与 `MAX_MEDIA_BYTES` 对齐的 JSON 上限。
const MAX_VIDEO_JSON_BYTES: usize = MAX_MEDIA_BYTES + 4 * 1024 * 1024;
/// 上游错误体最多读 64 KiB 用于提取可读错误摘要。
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// `extraBody` 最大 64 KiB（与图像链路保持一致）。
const MAX_EXTRA_BODY_BYTES: usize = 64 * 1024;
/// 上游返回的下载 URL 长度上限。
const MAX_MEDIA_URL_BYTES: usize = 2048;
/// 单次 HTTP 提交/轮询请求的连接/读取超时上限。
const MAX_SINGLE_API_CALL_MS: u64 = 60_000;
/// 阶段 2 只读轮询遇到瞬态网络/5xx/429 错误时最多连续容忍次数（绝不应用于 Submit）。
const MAX_TRANSIENT_POLL_ERRORS: u32 = 3;
/// Runway API 固定版本头。
const RUNWAY_API_VERSION: &str = "2024-11-06";

// ─────────────────────────── 零依赖内存清零包装器 ───────────────────────────

/// 可在离开作用域时主动覆写清零的敏感值接口。
pub trait Zeroize {
    fn zeroize(&mut self);
}

impl Zeroize for String {
    fn zeroize(&mut self) {
        // SAFETY: 仅把已初始化字节逐个 volatile 覆写为 0（全 0 仍是合法 UTF-8），随后立即 clear。
        unsafe {
            let bytes = self.as_bytes_mut();
            for byte in bytes {
                std::ptr::write_volatile(byte, 0);
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        }
        self.clear();
    }
}

impl Zeroize for Vec<u8> {
    fn zeroize(&mut self) {
        for byte in self.iter_mut() {
            // SAFETY: 指向本 Vec 独占元素。
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.clear();
    }
}

/// 离域即清零且 `Debug` 自动脱敏的敏感数据包装器（不依赖外部 `zeroize` crate）。
#[derive(Clone, PartialEq, Eq)]
pub struct Zeroizing<T: Zeroize>(T);

impl<T: Zeroize> Zeroizing<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }
}

impl Zeroizing<String> {
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl<T: Zeroize> std::ops::Deref for Zeroizing<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: Zeroize> std::ops::DerefMut for Zeroizing<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T: Zeroize> AsRef<T> for Zeroizing<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl AsRef<str> for Zeroizing<String> {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

impl<T: Zeroize> From<T> for Zeroizing<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T: Zeroize> Drop for Zeroizing<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> std::fmt::Debug for Zeroizing<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Zeroizing([REDACTED])")
    }
}

// ───────────────────────────── 公开数据结构 ─────────────────────────────

/// 调用云端视频生成适配器所需的渠道上下文。
#[derive(Debug, Clone)]
pub struct VideoProviderContext {
    pub provider: Provider,
    pub base_url: String,
    pub api_key: Zeroizing<String>,
    pub model: String,
    pub timeout_ms: u64,
    pub allow_http_loopback: bool,
}

/// 首帧 / 尾帧图生视频的参考帧输入。
#[derive(Debug, Clone)]
pub struct VideoFrameInput {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl VideoFrameInput {
    /// 编码为 `data:{mime};base64,...` 形式供上游图生视频接口消费。
    pub fn to_data_url(&self) -> String {
        format!(
            "data:{};base64,{}",
            self.media_type.trim(),
            BASE64.encode(&self.bytes)
        )
    }
}

/// 云端视频生成完成并落盘后的结果元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoGenerateOutcome {
    pub media_type: String,
    pub bytes: u64,
    pub upstream_job_id: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
}

/// 云端视频适配器统一错误类型（带脱敏后的可读消息与稳定 `ApiErrorCode`）。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct VideoAdapterError {
    pub code: ApiErrorCode,
    pub message: String,
}

impl VideoAdapterError {
    pub fn new(code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<VideoAdapterError> for ApiError {
    fn from(error: VideoAdapterError) -> Self {
        let retryable = matches!(
            error.code,
            ApiErrorCode::RateLimited | ApiErrorCode::ServiceUnavailable
        );
        Self {
            code: error.code,
            message: error.message,
            retryable,
        }
    }
}

// ───────────────────────────── 智能协议识别 ─────────────────────────────

/// 按显式协议、模型名与渠道类型推导最终视频生成协议。
///
/// 当 `explicit` 为 `None` 或 `Some(VideoProtocol::Auto)` 时，优先依据 `model` 特征匹配
/// （便于通过 `OpenAiCompat` 中转站调用各家模型），再按 `provider` 兜底。
pub fn resolve_protocol(
    explicit: Option<VideoProtocol>,
    provider: Provider,
    model: &str,
) -> VideoProtocol {
    if let Some(protocol) = explicit {
        if protocol != VideoProtocol::Auto {
            return protocol;
        }
    }

    let lowered = model.trim().to_ascii_lowercase();
    if lowered.contains("sora") {
        return VideoProtocol::OpenAiVideos;
    }
    if lowered.contains("veo") {
        return VideoProtocol::GoogleVeo;
    }
    if lowered.contains("kling") {
        return VideoProtocol::Kling;
    }
    if lowered.contains("runway")
        || lowered.contains("gen3")
        || lowered.contains("gen-3")
        || lowered.contains("gen4")
        || lowered.contains("gen-4")
    {
        return VideoProtocol::Runway;
    }
    if lowered.contains("dashscope")
        || lowered.contains("wanx")
        || lowered == "wan"
        || lowered.starts_with("wan2")
        || lowered.starts_with("wan-")
        || lowered.starts_with("wan_")
        || lowered.contains("/wan")
        || lowered.contains("-wan2")
    {
        return VideoProtocol::DashScopeVideo;
    }
    if lowered.contains("seedance") || lowered.contains("doubao") {
        return VideoProtocol::SeedanceArk;
    }

    match provider {
        Provider::OpenAi => VideoProtocol::OpenAiVideos,
        Provider::Google => VideoProtocol::GoogleVeo,
        Provider::DashScope => VideoProtocol::DashScopeVideo,
        Provider::Seedream => VideoProtocol::SeedanceArk,
        Provider::OpenAiCompat | Provider::Xai | Provider::Zhipu => {
            VideoProtocol::CompatVideoGenerations
        }
    }
}

// ──────────────────────────── 三阶段异步主入口 ────────────────────────────

#[derive(Debug, Clone, Copy)]
struct PollSchedule {
    initial_ms: u64,
    max_ms: u64,
}

impl PollSchedule {
    /// 生产默认退避间隔：首轮 2s，后续 4s。
    const DEFAULT: Self = Self {
        initial_ms: 2_000,
        max_ms: 4_000,
    };
}

/// 执行完整的云端 AI 视频生成三阶段异步管线（Submit → Poll → Stream Download）。
pub async fn generate_cloud_video<F>(
    ctx: &VideoProviderContext,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
    dest_file: &Path,
    on_progress: F,
) -> Result<VideoGenerateOutcome, VideoAdapterError>
where
    F: Fn(u8, Option<&str>) + Send + Sync,
{
    generate_cloud_video_with_schedule(
        ctx,
        req,
        first_frame,
        last_frame,
        dest_file,
        on_progress,
        PollSchedule::DEFAULT,
    )
    .await
}

async fn generate_cloud_video_with_schedule<F>(
    ctx: &VideoProviderContext,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
    dest_file: &Path,
    on_progress: F,
    schedule: PollSchedule,
) -> Result<VideoGenerateOutcome, VideoAdapterError>
where
    F: Fn(u8, Option<&str>) + Send + Sync,
{
    let base_url = validate_base_url(&ctx.base_url, ctx.allow_http_loopback)?;
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ctx.model.trim())
        .to_owned();
    if model.is_empty() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "视频生成模型名称不能为空",
        ));
    }
    if req.prompt.trim().is_empty() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "视频生成提示词不能为空",
        ));
    }

    let protocol = resolve_protocol(req.protocol, ctx.provider, &model);
    let total_budget = Duration::from_millis(ctx.timeout_ms.max(1));
    let deadline = tokio::time::Instant::now() + total_budget;

    let client = build_api_client(&base_url, total_budget)?;

    // ── 阶段 1：Submit（绝不盲目重试，防止重复扣费） ──────────────────────
    on_progress(5, None);
    let submit_outcome = submit_video_job(
        &client,
        protocol,
        &base_url,
        ctx,
        &model,
        req,
        first_frame,
        last_frame,
        deadline,
    )
    .await?;

    // ── 阶段 2：Poll（若阶段 1 已同步返回成品则跳过） ─────────────────────
    let terminal = match submit_outcome {
        SubmitResult::Immediate {
            task_id,
            payload,
        } => {
            if let Some(ref id) = task_id {
                on_progress(90, Some(id.as_str()));
            } else {
                on_progress(90, None);
            }
            PollTerminal { task_id, payload }
        }
        SubmitResult::Pending {
            task_id,
            primary_poll_url,
            fallback_poll_url,
            initial_progress,
        } => {
            let pct = initial_progress.unwrap_or(10).clamp(5, 90);
            on_progress(pct, Some(task_id.as_str()));
            poll_video_job(
                &client,
                protocol,
                ctx,
                &task_id,
                primary_poll_url,
                fallback_poll_url,
                deadline,
                schedule,
                pct,
                &on_progress,
            )
            .await?
        }
    };

    // ── 阶段 3：Stream Download / Decode 落盘 ─────────────────────────────
    on_progress(95, terminal.task_id.as_deref());
    let metadata = extract_video_metadata(&terminal.payload);
    let downloaded = materialize_video_output(
        &client,
        protocol,
        &base_url,
        ctx,
        terminal.task_id.as_deref(),
        &terminal.payload,
        dest_file,
        deadline,
    )
    .await?;

    on_progress(100, terminal.task_id.as_deref());

    Ok(VideoGenerateOutcome {
        media_type: downloaded.media_type,
        bytes: downloaded.bytes,
        upstream_job_id: terminal.task_id,
        width: metadata.width,
        height: metadata.height,
        duration_ms: metadata.duration_ms,
    })
}

// ───────────────────────────── 阶段 1：Submit ─────────────────────────────

enum SubmitResult {
    Immediate {
        task_id: Option<String>,
        payload: Value,
    },
    Pending {
        task_id: String,
        primary_poll_url: reqwest::Url,
        fallback_poll_url: Option<reqwest::Url>,
        initial_progress: Option<u8>,
    },
}

struct PollTerminal {
    task_id: Option<String>,
    payload: Value,
}

#[allow(clippy::too_many_arguments)]
async fn submit_video_job(
    client: &reqwest::Client,
    protocol: VideoProtocol,
    base_url: &reqwest::Url,
    ctx: &VideoProviderContext,
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
    deadline: tokio::time::Instant,
) -> Result<SubmitResult, VideoAdapterError> {
    let has_first_frame = first_frame.is_some();
    let (submit_url, body) = match protocol {
        VideoProtocol::OpenAiVideos => (
            join_api_path(base_url, "videos"),
            build_openai_videos_body(model, req, first_frame, last_frame)?,
        ),
        VideoProtocol::CompatVideoGenerations => (
            join_api_path(base_url, "video/generations"),
            build_compat_video_body(model, req, first_frame, last_frame)?,
        ),
        VideoProtocol::GoogleVeo => {
            let veo_base = strip_google_interactions_suffix(base_url);
            let safe_model = sanitize_url_segment(model, "model")?;
            (
                join_api_path(&veo_base, &format!("models/{safe_model}:predictLongRunning")),
                build_google_veo_body(req, first_frame, last_frame)?,
            )
        }
        VideoProtocol::Kling => {
            let endpoint = if has_first_frame {
                "videos/image2video"
            } else {
                "videos/text2video"
            };
            (
                join_api_path(base_url, endpoint),
                build_kling_body(model, req, first_frame, last_frame)?,
            )
        }
        VideoProtocol::Runway => {
            let endpoint = if has_first_frame {
                "image_to_video"
            } else {
                "text_to_video"
            };
            (
                join_api_path(base_url, endpoint),
                build_runway_body(model, req, first_frame, last_frame)?,
            )
        }
        VideoProtocol::DashScopeVideo => (
            join_api_path(base_url, "services/aigc/video-generation/video-synthesis"),
            build_dashscope_body(model, req, first_frame, last_frame)?,
        ),
        VideoProtocol::SeedanceArk => (
            join_api_path(base_url, "contents/generations/tasks"),
            build_seedance_body(model, req, first_frame, last_frame)?,
        ),
        VideoProtocol::Auto => {
            return Err(VideoAdapterError::new(
                ApiErrorCode::InternalError,
                "协议识别未收敛到具体视频协议",
            ));
        }
    };

    let mut builder = client.post(submit_url).json(&body);
    builder = apply_protocol_headers(builder, protocol, ctx, true);

    let per_call = remaining_call_timeout(deadline)?;
    let response = tokio::time::timeout(per_call, builder.send())
        .await
        .map_err(|_| {
            VideoAdapterError::new(
                ApiErrorCode::ServiceUnavailable,
                "提交云端视频生成任务超时",
            )
        })?
        .map_err(|error| {
            VideoAdapterError::new(
                ApiErrorCode::ServiceUnavailable,
                format!(
                    "无法连接云端视频服务：{}",
                    redact_secrets(&error.to_string(), &[Some(ctx.api_key.as_str())])
                ),
            )
        })?;

    let payload = read_json_or_upstream_error(response, protocol, ctx, "提交视频任务").await?;
    check_business_error(protocol, &payload, ctx)?;

    let task_id = extract_task_id(protocol, &payload);
    let status = inspect_task_status(protocol, &payload, ctx)?;

    match status {
        TaskStatus::Failed(reason) => Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("{} 视频任务提交即失败：{reason}", protocol.label()),
        )),
        TaskStatus::Succeeded => Ok(SubmitResult::Immediate { task_id, payload }),
        TaskStatus::Pending { progress } => {
            // 同步直出兼容：部分中转站在 /video/generations 直接返回视频 URL/base64 且无 status 字段
            if extract_video_output(&payload).is_some()
                && !payload_explicitly_pending(protocol, &payload)
            {
                return Ok(SubmitResult::Immediate { task_id, payload });
            }
            let Some(task_id) = task_id else {
                return Err(VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    format!(
                        "{} 提交响应既未返回成品视频，也未返回可轮询的任务 ID",
                        protocol.label()
                    ),
                ));
            };
            let (primary_poll_url, fallback_poll_url) = build_poll_urls(
                protocol,
                base_url,
                &task_id,
                has_first_frame,
                &payload,
            )?;
            Ok(SubmitResult::Pending {
                task_id,
                primary_poll_url,
                fallback_poll_url,
                initial_progress: progress,
            })
        }
    }
}

fn build_openai_videos_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut body = json!({
        "model": model,
        "prompt": req.prompt.trim(),
    });
    if let Some(seconds) = req.duration_seconds {
        body["seconds"] = json!(seconds);
    }
    if let Some(size) = resolve_openai_video_size(
        req.resolution.as_deref(),
        req.aspect_ratio.as_deref(),
    ) {
        body["size"] = json!(size);
    }
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        body["aspect_ratio"] = json!(ar);
    }
    if let Some(neg) = non_empty(req.negative_prompt.as_deref()) {
        body["negative_prompt"] = json!(neg);
    }
    if let Some(fps) = req.fps {
        body["fps"] = json!(fps);
    }
    if let Some(seed) = req.seed {
        body["seed"] = json!(seed);
    }
    if let Some(frame) = first_frame {
        body["input_reference"] = json!(frame.to_data_url());
    }
    if let Some(frame) = last_frame {
        body["last_frame"] = json!(frame.to_data_url());
    }
    merge_video_extra_body(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_compat_video_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut body = json!({
        "model": model,
        "prompt": req.prompt.trim(),
    });
    if let Some(neg) = non_empty(req.negative_prompt.as_deref()) {
        body["negative_prompt"] = json!(neg);
    }
    if let Some(duration) = req.duration_seconds {
        body["duration"] = json!(duration);
    }
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        body["aspect_ratio"] = json!(ar);
    }
    if let Some(res) = non_empty(req.resolution.as_deref()) {
        body["resolution"] = json!(res);
    }
    if let Some(fps) = req.fps {
        body["fps"] = json!(fps);
    }
    if let Some(frame) = first_frame {
        let data_url = frame.to_data_url();
        body["image_url"] = json!(data_url);
        body["first_frame_image"] = json!(data_url);
    }
    if let Some(frame) = last_frame {
        body["last_frame_image"] = json!(frame.to_data_url());
    }
    if let Some(audio) = req.generate_audio {
        body["generate_audio"] = json!(audio);
    }
    if let Some(seed) = req.seed {
        body["seed"] = json!(seed);
    }
    merge_video_extra_body(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_google_veo_body(
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut instance = json!({
        "prompt": req.prompt.trim(),
    });
    if let Some(frame) = first_frame {
        instance["image"] = json!({
            "bytesBase64Encoded": BASE64.encode(&frame.bytes),
            "mimeType": frame.media_type.trim(),
        });
    }
    if let Some(frame) = last_frame {
        instance["lastFrame"] = json!({
            "bytesBase64Encoded": BASE64.encode(&frame.bytes),
            "mimeType": frame.media_type.trim(),
        });
    }

    let mut parameters = serde_json::Map::new();
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        parameters.insert("aspectRatio".into(), json!(ar));
    }
    if let Some(duration) = req.duration_seconds {
        parameters.insert("durationSeconds".into(), json!(duration));
    }
    if let Some(res) = non_empty(req.resolution.as_deref()) {
        parameters.insert("resolution".into(), json!(res));
    }
    if let Some(neg) = non_empty(req.negative_prompt.as_deref()) {
        parameters.insert("negativePrompt".into(), json!(neg));
    }
    if let Some(audio) = req.generate_audio {
        parameters.insert("generateAudio".into(), json!(audio));
    }
    if let Some(seed) = req.seed {
        parameters.insert("seed".into(), json!(seed));
    }

    let mut body = json!({
        "instances": [instance],
        "parameters": Value::Object(parameters),
    });
    merge_video_extra_body_nested_parameters(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_kling_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut body = json!({
        "model_name": model,
        "prompt": req.prompt.trim(),
    });
    if let Some(neg) = non_empty(req.negative_prompt.as_deref()) {
        body["negative_prompt"] = json!(neg);
    }
    if let Some(duration) = req.duration_seconds {
        body["duration"] = json!(duration.to_string());
    }
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        body["aspect_ratio"] = json!(ar);
    }
    if let Some(frame) = first_frame {
        body["image"] = json!(frame.to_data_url());
    }
    if let Some(frame) = last_frame {
        body["image_tail"] = json!(frame.to_data_url());
    }
    merge_video_extra_body(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_runway_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut body = json!({
        "model": model,
        "promptText": req.prompt.trim(),
    });
    if let Some(frame) = first_frame {
        body["promptImage"] = json!(frame.to_data_url());
    }
    if let Some(frame) = last_frame {
        body["lastFrame"] = json!(frame.to_data_url());
    }
    if let Some(duration) = req.duration_seconds {
        body["duration"] = json!(duration);
    }
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        body["ratio"] = json!(map_runway_ratio(ar));
    }
    if let Some(seed) = req.seed {
        body["seed"] = json!(seed);
    }
    merge_video_extra_body(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_dashscope_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut input = json!({
        "prompt": req.prompt.trim(),
    });
    if let Some(neg) = non_empty(req.negative_prompt.as_deref()) {
        input["negative_prompt"] = json!(neg);
    }
    if let Some(frame) = first_frame {
        let data_url = frame.to_data_url();
        input["img_url"] = json!(data_url);
        if last_frame.is_some() {
            input["first_frame_url"] = json!(data_url);
        }
    }
    if let Some(frame) = last_frame {
        input["last_frame_url"] = json!(frame.to_data_url());
    }

    let mut parameters = serde_json::Map::new();
    if let Some(duration) = req.duration_seconds {
        parameters.insert("duration".into(), json!(duration));
    }
    if let Some(res) = non_empty(req.resolution.as_deref()) {
        if res.contains('x') || res.contains('X') {
            parameters.insert("size".into(), json!(res.replace(['x', 'X'], "*")));
        } else {
            parameters.insert("resolution".into(), json!(res.to_ascii_uppercase()));
        }
    }
    if let Some(audio) = req.generate_audio {
        parameters.insert("audio".into(), json!(audio));
    }
    if let Some(seed) = req.seed {
        parameters.insert("seed".into(), json!(seed));
    }

    let mut body = json!({
        "model": model,
        "input": input,
        "parameters": Value::Object(parameters),
    });
    merge_video_extra_body_nested_parameters(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

fn build_seedance_body(
    model: &str,
    req: &VideoGenerateRequest,
    first_frame: Option<&VideoFrameInput>,
    last_frame: Option<&VideoFrameInput>,
) -> Result<Value, VideoAdapterError> {
    let mut content = vec![json!({
        "type": "text",
        "text": req.prompt.trim(),
    })];
    if let Some(frame) = first_frame {
        content.push(json!({
            "type": "image_url",
            "image_url": { "url": frame.to_data_url() },
            "role": "first_frame",
        }));
    }
    if let Some(frame) = last_frame {
        content.push(json!({
            "type": "image_url",
            "image_url": { "url": frame.to_data_url() },
            "role": "last_frame",
        }));
    }

    let mut body = json!({
        "model": model,
        "content": content,
    });
    if let Some(duration) = req.duration_seconds {
        body["duration"] = json!(duration);
    }
    if let Some(ar) = non_empty(req.aspect_ratio.as_deref()) {
        body["ratio"] = json!(ar);
    }
    if let Some(res) = non_empty(req.resolution.as_deref()) {
        body["resolution"] = json!(res);
    }
    if let Some(fps) = req.fps {
        body["fps"] = json!(fps);
    }
    if let Some(audio) = req.generate_audio {
        body["generate_audio"] = json!(audio);
    }
    if let Some(seed) = req.seed {
        body["seed"] = json!(seed);
    }
    merge_video_extra_body(&mut body, req.extra_body.as_ref())?;
    Ok(body)
}

// ────────────────────────────── 阶段 2：Poll ──────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn poll_video_job<F>(
    client: &reqwest::Client,
    protocol: VideoProtocol,
    ctx: &VideoProviderContext,
    task_id: &str,
    primary_poll_url: reqwest::Url,
    mut fallback_poll_url: Option<reqwest::Url>,
    deadline: tokio::time::Instant,
    schedule: PollSchedule,
    initial_progress: u8,
    on_progress: &F,
) -> Result<PollTerminal, VideoAdapterError>
where
    F: Fn(u8, Option<&str>) + Send + Sync,
{
    let mut current_url = primary_poll_url;
    let mut interval_ms = schedule.initial_ms.max(1);
    let max_interval_ms = schedule.max_ms.max(interval_ms);
    let mut poll_round: u32 = 0;
    let mut last_progress = initial_progress;
    let mut consecutive_transient_errors: u32 = 0;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(VideoAdapterError::new(
                ApiErrorCode::UpstreamError,
                format!(
                    "云端视频生成超时（已等待 {}ms，任务 ID：{task_id}）",
                    ctx.timeout_ms
                ),
            ));
        }

        let remaining = deadline.saturating_duration_since(now);
        let sleep_dur = Duration::from_millis(interval_ms).min(remaining);
        tokio::time::sleep(sleep_dur).await;

        if tokio::time::Instant::now() >= deadline {
            return Err(VideoAdapterError::new(
                ApiErrorCode::UpstreamError,
                format!(
                    "云端视频生成超时（已等待 {}ms，任务 ID：{task_id}）",
                    ctx.timeout_ms
                ),
            ));
        }

        poll_round += 1;
        // 退避策略：首轮 2s，后续平滑上升至 4s
        interval_ms = interval_ms.saturating_mul(2).min(max_interval_ms);

        let mut builder = client.get(current_url.clone());
        builder = apply_protocol_headers(builder, protocol, ctx, false);

        let per_call = remaining_call_timeout(deadline)?;
        let send_result = tokio::time::timeout(per_call, builder.send()).await;
        let response = match send_result {
            Ok(Ok(resp)) => resp,
            Ok(Err(error)) => {
                consecutive_transient_errors += 1;
                if consecutive_transient_errors <= MAX_TRANSIENT_POLL_ERRORS {
                    continue;
                }
                return Err(VideoAdapterError::new(
                    ApiErrorCode::ServiceUnavailable,
                    format!(
                        "轮询视频任务状态连续失败：{}",
                        redact_secrets(&error.to_string(), &[Some(ctx.api_key.as_str())])
                    ),
                ));
            }
            Err(_) => {
                consecutive_transient_errors += 1;
                if consecutive_transient_errors <= MAX_TRANSIENT_POLL_ERRORS
                    && tokio::time::Instant::now() < deadline
                {
                    continue;
                }
                return Err(VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    format!("轮询视频任务超时（任务 ID：{task_id}）"),
                ));
            }
        };

        let status_code = response.status().as_u16();
        // 兼容站 404 时自动切一次备用 /tasks/{id} 端点
        if status_code == 404 {
            if let Some(alt_url) = fallback_poll_url.take() {
                current_url = alt_url;
                continue;
            }
        }
        // 仅对只读 GET 轮询容忍短暂限流/网关抖动
        if matches!(status_code, 429 | 502 | 503 | 504)
            && consecutive_transient_errors < MAX_TRANSIENT_POLL_ERRORS
        {
            consecutive_transient_errors += 1;
            continue;
        }

        let payload = read_json_or_upstream_error(response, protocol, ctx, "轮询视频任务").await?;
        consecutive_transient_errors = 0;

        check_business_error(protocol, &payload, ctx)?;

        match inspect_task_status(protocol, &payload, ctx)? {
            TaskStatus::Succeeded => {
                return Ok(PollTerminal {
                    task_id: Some(task_id.to_owned()),
                    payload,
                });
            }
            TaskStatus::Failed(reason) => {
                return Err(VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    format!("{} 视频任务生成失败：{reason}", protocol.label()),
                ));
            }
            TaskStatus::Pending { progress } => {
                let next_progress = match progress {
                    Some(pct) => pct.clamp(5, 94),
                    None => {
                        let estimated = last_progress.saturating_add(if poll_round <= 4 { 6 } else { 3 });
                        estimated.min(90)
                    }
                };
                if next_progress >= last_progress {
                    last_progress = next_progress;
                }
                on_progress(last_progress, Some(task_id));
            }
        }
    }
}

fn build_poll_urls(
    protocol: VideoProtocol,
    base_url: &reqwest::Url,
    task_id: &str,
    has_first_frame: bool,
    submit_payload: &Value,
) -> Result<(reqwest::Url, Option<reqwest::Url>), VideoAdapterError> {
    // 若中转站显式返回同源 poll_url / status_url，则优先使用
    if let Some(explicit_poll) = extract_str_by_paths(submit_payload, &[&["poll_url"], &["status_url"]]) {
        if let Ok(parsed) = reqwest::Url::parse(explicit_poll) {
            if parsed.origin() == base_url.origin()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none()
            {
                return Ok((parsed, None));
            }
        }
    }

    match protocol {
        VideoProtocol::OpenAiVideos => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            Ok((join_api_path(base_url, &format!("videos/{safe_id}")), None))
        }
        VideoProtocol::CompatVideoGenerations => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            Ok((
                join_api_path(base_url, &format!("video/generations/{safe_id}")),
                Some(join_api_path(base_url, &format!("tasks/{safe_id}"))),
            ))
        }
        VideoProtocol::GoogleVeo => {
            let veo_base = strip_google_interactions_suffix(base_url);
            let safe_op = sanitize_operation_path(task_id)?;
            Ok((join_api_path(&veo_base, &safe_op), None))
        }
        VideoProtocol::Kling => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            let prefix = if has_first_frame {
                "videos/image2video"
            } else {
                "videos/text2video"
            };
            Ok((join_api_path(base_url, &format!("{prefix}/{safe_id}")), None))
        }
        VideoProtocol::Runway => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            Ok((join_api_path(base_url, &format!("tasks/{safe_id}")), None))
        }
        VideoProtocol::DashScopeVideo => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            Ok((join_api_path(base_url, &format!("tasks/{safe_id}")), None))
        }
        VideoProtocol::SeedanceArk => {
            let safe_id = sanitize_url_segment(task_id, "task_id")?;
            Ok((
                join_api_path(base_url, &format!("contents/generations/tasks/{safe_id}")),
                None,
            ))
        }
        VideoProtocol::Auto => Err(VideoAdapterError::new(
            ApiErrorCode::InternalError,
            "协议识别未收敛到具体视频协议",
        )),
    }
}

// ──────────────────────────── 阶段 3：Download ────────────────────────────

enum VideoOutputRef<'a> {
    Url(&'a str),
    Base64(&'a str),
}

#[allow(clippy::too_many_arguments)]
async fn materialize_video_output(
    client: &reqwest::Client,
    protocol: VideoProtocol,
    base_url: &reqwest::Url,
    ctx: &VideoProviderContext,
    task_id: Option<&str>,
    payload: &Value,
    dest_file: &Path,
    deadline: tokio::time::Instant,
) -> Result<DownloadedMediaFile, VideoAdapterError> {
    if let Some(output) = extract_video_output(payload) {
        return match output {
            VideoOutputRef::Url(url) => {
                download_video_url(client, protocol, base_url, ctx, url, dest_file, deadline).await
            }
            VideoOutputRef::Base64(encoded) => write_base64_video_to_file(encoded, dest_file),
        };
    }

    // OpenAI `/videos/{id}/content` 二进制直出回退（无外链时）
    if protocol == VideoProtocol::OpenAiVideos {
        if let Some(id) = task_id {
            let safe_id = sanitize_url_segment(id, "task_id")?;
            let content_url = join_api_path(base_url, &format!("videos/{safe_id}/content"));
            return download_authenticated_endpoint(
                client,
                protocol,
                base_url,
                ctx,
                content_url,
                dest_file,
                deadline,
            )
            .await;
        }
    }

    Err(VideoAdapterError::new(
        ApiErrorCode::UpstreamError,
        format!(
            "{} 任务已完成，但响应中未找到可下载的视频地址或视频数据",
            protocol.label()
        ),
    ))
}

async fn download_video_url(
    client: &reqwest::Client,
    protocol: VideoProtocol,
    base_url: &reqwest::Url,
    ctx: &VideoProviderContext,
    raw_url: &str,
    dest_file: &Path,
    deadline: tokio::time::Instant,
) -> Result<DownloadedMediaFile, VideoAdapterError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MEDIA_URL_BYTES {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的视频地址为空或超过 2048 字符",
        ));
    }

    // 兼容部分上游把 data:video/mp4;base64,... 放在 url 字段中
    if trimmed.starts_with("data:") {
        return write_base64_video_to_file(trimmed, dest_file);
    }

    let parsed = reqwest::Url::parse(trimmed).map_err(|_| {
        VideoAdapterError::new(ApiErrorCode::UpstreamError, "上游返回的视频地址不合法")
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的视频地址不得包含凭据或片段",
        ));
    }

    let same_origin = parsed.origin() == base_url.origin();
    let is_loopback = is_loopback_url(&parsed);

    // 仅当目标与渠道同源，且满足 HTTPS 或显式允许的本机回环时，允许走带鉴权的同源直连流式下载
    // （用于 Gemini Files API 同源下载、OpenAI 同源 content 链接、以及本地回环中转/mock）。
    if same_origin && (parsed.scheme() == "https" || (ctx.allow_http_loopback && is_loopback)) {
        return download_authenticated_endpoint(
            client,
            protocol,
            base_url,
            ctx,
            parsed,
            dest_file,
            deadline,
        )
        .await;
    }

    // 任何公网跨源外链（以及未开启 allow_http_loopback 的所有 URL），
    // 一律交给带 SSRF 黑名单 + DNS 钉扎 + 重定向逐跳校验的流式下载器，且绝不附带 API Key。
    let remaining_ms = deadline
        .saturating_duration_since(tokio::time::Instant::now())
        .as_millis() as u64;
    let download_timeout_ms = remaining_ms.clamp(5_000, MAX_MEDIA_TIMEOUT_MS);
    let options = DownloadOptions {
        max_bytes: MAX_MEDIA_BYTES,
        timeout_ms: download_timeout_ms,
        allow_http: ctx.allow_http_loopback,
        allow_fake_ip_domain: true,
    };

    ssrf_download::download_public_media_to_file(
        trimmed,
        dest_file,
        MAX_MEDIA_BYTES,
        download_timeout_ms,
        options,
    )
    .await
    .map_err(|error| map_download_error(error, ctx))
}

async fn download_authenticated_endpoint(
    client: &reqwest::Client,
    protocol: VideoProtocol,
    base_url: &reqwest::Url,
    ctx: &VideoProviderContext,
    endpoint: reqwest::Url,
    dest_file: &Path,
    deadline: tokio::time::Instant,
) -> Result<DownloadedMediaFile, VideoAdapterError> {
    let mut builder = client.get(endpoint.clone());
    builder = apply_protocol_headers(builder, protocol, ctx, false);

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "下载视频前任务预算已耗尽",
        ));
    }

    let response = tokio::time::timeout_at(deadline, builder.send())
        .await
        .map_err(|_| VideoAdapterError::new(ApiErrorCode::UpstreamError, "下载视频流超时"))?
        .map_err(|error| {
            VideoAdapterError::new(
                ApiErrorCode::ServiceUnavailable,
                format!(
                    "请求视频流失败：{}",
                    redact_secrets(&error.to_string(), &[Some(ctx.api_key.as_str())])
                ),
            )
        })?;

    let status = response.status();
    // 若同源鉴权端点返回 301/302/303/307/308 重定向到签名 CDN：
    // 绝不带 API Key 跟随，提取 Location 后走无鉴权的公网 SSRF 安全下载。
    if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    "视频内容端点返回重定向但缺少 Location 头",
                )
            })?;
        let next_url = endpoint.join(location).map_err(|_| {
            VideoAdapterError::new(ApiErrorCode::UpstreamError, "视频重定向地址不合法")
        })?;
        // 如果跳转到了同源（例如同机 mock 重定向到静态文件）且合法，允许流式下载；否则强制走公网 SSRF 下载器
        if next_url.origin() == base_url.origin()
            && (next_url.scheme() == "https"
                || (ctx.allow_http_loopback && is_loopback_url(&next_url)))
        {
            let follow_resp = tokio::time::timeout_at(deadline, client.get(next_url).send())
                .await
                .map_err(|_| VideoAdapterError::new(ApiErrorCode::UpstreamError, "下载视频流超时"))?
                .map_err(|error| {
                    VideoAdapterError::new(
                        ApiErrorCode::ServiceUnavailable,
                        format!(
                            "跟随同源视频下载失败：{}",
                            redact_secrets(&error.to_string(), &[Some(ctx.api_key.as_str())])
                        ),
                    )
                })?;
            if !follow_resp.status().is_success() {
                return Err(VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    format!("下载视频流返回 HTTP {}", follow_resp.status().as_u16()),
                ));
            }
            return stream_response_to_file(follow_resp, dest_file, MAX_MEDIA_BYTES, deadline)
                .await
                .map_err(|error| map_download_error(error, ctx));
        }
        let remaining_ms = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis() as u64;
        let download_timeout_ms = remaining_ms.clamp(5_000, MAX_MEDIA_TIMEOUT_MS);
        let options = DownloadOptions {
            max_bytes: MAX_MEDIA_BYTES,
            timeout_ms: download_timeout_ms,
            allow_http: ctx.allow_http_loopback,
            allow_fake_ip_domain: true,
        };
        return ssrf_download::download_public_media_to_file(
            next_url.as_str(),
            dest_file,
            MAX_MEDIA_BYTES,
            download_timeout_ms,
            options,
        )
        .await
        .map_err(|error| map_download_error(error, ctx));
    }

    if !status.is_success() {
        return Err(map_http_error(response, protocol, ctx, "下载视频内容").await);
    }

    stream_response_to_file(response, dest_file, MAX_MEDIA_BYTES, deadline)
        .await
        .map_err(|error| map_download_error(error, ctx))
}

fn write_base64_video_to_file(
    raw_encoded: &str,
    dest_file: &Path,
) -> Result<DownloadedMediaFile, VideoAdapterError> {
    let trimmed = raw_encoded.trim();
    let payload = match trimmed.strip_prefix("data:") {
        Some(rest) => rest
            .split_once(',')
            .map(|(_, data)| data.trim())
            .unwrap_or(""),
        None => trimmed,
    };
    if payload.is_empty() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的 base64 视频数据为空",
        ));
    }

    let max_b64_len = (MAX_MEDIA_BYTES / 3).saturating_mul(4).saturating_add(16);
    if payload.len() > max_b64_len {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("上游返回的 base64 视频数据超过上限 {MAX_MEDIA_BYTES} 字节"),
        ));
    }

    // 去除偶见换行符再解码
    let bytes = if payload.contains('\n') || payload.contains('\r') {
        let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        BASE64.decode(compact.as_bytes())
    } else {
        BASE64.decode(payload.as_bytes())
    }
    .map_err(|_| {
        VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的 base64 视频数据无法解码",
        )
    })?;

    if bytes.is_empty() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "解码后的视频数据为空",
        ));
    }
    if bytes.len() > MAX_MEDIA_BYTES {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("解码后的视频超过上限 {MAX_MEDIA_BYTES} 字节"),
        ));
    }

    let media_type = sniff_media_mime(&bytes).ok_or_else(|| {
        VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的 base64 数据不是受支持的视频或媒体格式",
        )
    })?;

    if let Some(parent) = dest_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                VideoAdapterError::new(
                    ApiErrorCode::InternalError,
                    format!("创建视频落盘目录失败：{error}"),
                )
            })?;
        }
    }

    let base_name = dest_file
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("video");
    let tmp_path = dest_file.with_file_name(format!(
        ".{base_name}.{}.part",
        uuid::Uuid::new_v4().simple()
    ));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(&bytes)?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp_path, dest_file)?;
        Ok(())
    })();

    if let Err(error) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(VideoAdapterError::new(
            ApiErrorCode::InternalError,
            format!("写入解码视频文件失败：{error}"),
        ));
    }

    Ok(DownloadedMediaFile {
        media_type: media_type.to_owned(),
        bytes: bytes.len() as u64,
    })
}

// ────────────────────────── 状态与字段提取器 ──────────────────────────

enum TaskStatus {
    Pending { progress: Option<u8> },
    Succeeded,
    Failed(String),
}

fn check_business_error(
    protocol: VideoProtocol,
    payload: &Value,
    ctx: &VideoProviderContext,
) -> Result<(), VideoAdapterError> {
    // Kling 风格：{ "code": 0, "message": "SUCCEED", "data": ... }；非 0 为业务失败
    if protocol == VideoProtocol::Kling {
        if let Some(code) = payload.get("code").and_then(Value::as_i64) {
            if code != 0 {
                let raw_msg = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Kling 返回非零错误码");
                return Err(VideoAdapterError::new(
                    ApiErrorCode::UpstreamError,
                    format!(
                        "可灵 Kling 错误（code={code}）：{}",
                        sanitize_upstream_message(raw_msg, ctx)
                    ),
                ));
            }
        }
    }

    // 顶层非空 error 对象 / 非空错误文本（跳过 null、false、空串、空对象，避免中转站成功体误报）
    if let Some(err_obj) = payload.get("error").filter(|v| match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }) {
        let raw = err_obj
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err_obj.as_str())
            .unwrap_or("上游返回错误对象");
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!(
                "{} 返回错误：{}",
                protocol.label(),
                sanitize_upstream_message(raw, ctx)
            ),
        ));
    }

    Ok(())
}

fn inspect_task_status(
    protocol: VideoProtocol,
    payload: &Value,
    ctx: &VideoProviderContext,
) -> Result<TaskStatus, VideoAdapterError> {
    // Google Veo Long-Running Operation 语义：`done: true | false`
    if protocol == VideoProtocol::GoogleVeo {
        if let Some(done) = payload.get("done").and_then(Value::as_bool) {
            if done {
                if let Some(err_msg) = extract_failure_message(payload) {
                    return Ok(TaskStatus::Failed(sanitize_upstream_message(err_msg, ctx)));
                }
                return Ok(TaskStatus::Succeeded);
            }
            let progress = extract_progress(payload);
            return Ok(TaskStatus::Pending { progress });
        }
    }

    let raw_status = extract_str_by_paths(
        payload,
        &[
            &["status"],
            &["state"],
            &["task_status"],
            &["output", "task_status"],
            &["output", "status"],
            &["data", "task_status"],
            &["data", "status"],
        ],
    );

    if let Some(status_text) = raw_status {
        let normalized = status_text.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "succeeded" | "succeed" | "completed" | "complete" | "done" | "finish"
            | "finished" | "success" => {
                return Ok(TaskStatus::Succeeded);
            }
            "failed" | "fail" | "error" | "cancelled" | "canceled" | "expired" | "rejected"
            | "aborted" | "unknown" => {
                let raw_reason = extract_failure_message(payload).unwrap_or(status_text);
                return Ok(TaskStatus::Failed(sanitize_upstream_message(
                    raw_reason, ctx,
                )));
            }
            "queued" | "pending" | "submitted" | "processing" | "running" | "in_progress"
            | "in-progress" | "starting" | "throttled" | "created" | "waiting" => {
                return Ok(TaskStatus::Pending {
                    progress: extract_progress(payload),
                });
            }
            _ => {}
        }
    }

    if extract_video_output(payload).is_some() {
        return Ok(TaskStatus::Succeeded);
    }

    Ok(TaskStatus::Pending {
        progress: extract_progress(payload),
    })
}

fn payload_explicitly_pending(protocol: VideoProtocol, payload: &Value) -> bool {
    if protocol == VideoProtocol::GoogleVeo && payload.get("done").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    extract_str_by_paths(
        payload,
        &[
            &["status"],
            &["state"],
            &["task_status"],
            &["output", "task_status"],
            &["data", "task_status"],
            &["data", "status"],
        ],
    )
    .is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "queued"
                | "pending"
                | "submitted"
                | "processing"
                | "running"
                | "in_progress"
                | "in-progress"
                | "starting"
                | "throttled"
                | "created"
                | "waiting"
        )
    })
}

fn extract_task_id(protocol: VideoProtocol, payload: &Value) -> Option<String> {
    let paths: &[&[&str]] = match protocol {
        VideoProtocol::GoogleVeo => &[&["name"], &["operation_name"], &["id"]],
        VideoProtocol::DashScopeVideo => &[&["output", "task_id"], &["task_id"], &["id"]],
        VideoProtocol::Kling => &[&["data", "task_id"], &["task_id"], &["id"]],
        _ => &[
            &["id"],
            &["task_id"],
            &["taskId"],
            &["data", "task_id"],
            &["data", "id"],
            &["output", "task_id"],
            &["request_id"],
        ],
    };
    extract_str_by_paths(payload, paths).map(|s| s.trim().to_owned())
}

fn extract_progress(payload: &Value) -> Option<u8> {
    let candidates = [
        get_by_path(payload, &["progress"]),
        get_by_path(payload, &["progress_percent"]),
        get_by_path(payload, &["progressPercent"]),
        get_by_path(payload, &["data", "progress"]),
        get_by_path(payload, &["output", "progress"]),
        get_by_path(payload, &["metadata", "progressPercent"]),
        get_by_path(payload, &["metadata", "progress"]),
    ];
    for value in candidates.into_iter().flatten() {
        if let Some(pct) = parse_progress_value(value) {
            return Some(pct);
        }
    }
    None
}

fn parse_progress_value(value: &Value) -> Option<u8> {
    if let Some(n) = value.as_u64() {
        return Some(n.min(100) as u8);
    }
    if let Some(f) = value.as_f64() {
        if !f.is_finite() || f < 0.0 {
            return None;
        }
        let pct = if f <= 1.0 { f * 100.0 } else { f };
        return Some(pct.round().clamp(0.0, 100.0) as u8);
    }
    if let Some(text) = value.as_str() {
        let cleaned = text.trim().trim_end_matches('%').trim();
        if let Ok(n) = cleaned.parse::<f64>() {
            if n.is_finite() && n >= 0.0 {
                let pct = if n <= 1.0 && cleaned.contains('.') {
                    n * 100.0
                } else {
                    n
                };
                return Some(pct.round().clamp(0.0, 100.0) as u8);
            }
        }
    }
    None
}

fn extract_failure_message(payload: &Value) -> Option<&str> {
    extract_str_by_paths(
        payload,
        &[
            &["error", "message"],
            &["error"],
            &["failure"],
            &["failure_reason"],
            &["failureCode"],
            &["fail_reason"],
            &["output", "message"],
            &["output", "code"],
            &["data", "task_status_msg"],
            &["data", "error", "message"],
            &["task_status_msg"],
            &["message"],
        ],
    )
}

fn extract_video_output(payload: &Value) -> Option<VideoOutputRef<'_>> {
    // 1. 优先提取明确的视频外链 URL
    let url_paths: &[&[&str]] = &[
        &["video_url"],
        &["url"],
        &["output", "video_url"],
        &["output", "url"],
        &["content", "video_url"],
        &["content", "url"],
        &["data", "video_url"],
        &["data", "url"],
        &["result", "video_url"],
        &["result", "url"],
        &["video", "url"],
        &["video", "uri"],
    ];
    if let Some(url) = extract_str_by_paths(payload, url_paths) {
        return Some(VideoOutputRef::Url(url));
    }

    // 数组形态：output[0] (Runway / Replicate 风格，可能是字符串或对象)
    if let Some(first) = payload.get("output").and_then(Value::as_array).and_then(|a| a.first()) {
        if let Some(url) = first.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(VideoOutputRef::Url(url));
        }
        if let Some(url) = extract_str_by_paths(first, &[&["video_url"], &["url"], &["uri"]]) {
            return Some(VideoOutputRef::Url(url));
        }
    }

    // 数组形态：output.results[0].url (DashScope)
    if let Some(first) = get_by_path(payload, &["output", "results"])
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(url) = extract_str_by_paths(first, &[&["video_url"], &["url"]]) {
            return Some(VideoOutputRef::Url(url));
        }
    }

    // 数组形态：data[0].url / data[0].video_url / data[0].b64_json (Compat / OpenAI 兼容风格)
    if let Some(first) = payload.get("data").and_then(Value::as_array).and_then(|a| a.first()) {
        if let Some(url) = extract_str_by_paths(first, &[&["video_url"], &["url"]]) {
            return Some(VideoOutputRef::Url(url));
        }
        if let Some(b64) = extract_str_by_paths(first, &[&["b64_json"], &["video_base64"]]) {
            return Some(VideoOutputRef::Base64(b64));
        }
    }

    // Kling：data.task_result.videos[0].url
    if let Some(first) = get_by_path(payload, &["data", "task_result", "videos"])
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(url) = extract_str_by_paths(first, &[&["url"], &["video_url"]]) {
            return Some(VideoOutputRef::Url(url));
        }
    }

    // Seedance Ark：content[0].video_url
    if let Some(items) = payload.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(url) = extract_str_by_paths(item, &[&["video_url"], &["url"]]) {
                return Some(VideoOutputRef::Url(url));
            }
        }
    }

    // Google Veo：response.generateVideoResponse.generatedSamples[0].video.{uri, bytesBase64Encoded}
    if let Some(sample) = get_by_path(
        payload,
        &["response", "generateVideoResponse", "generatedSamples"],
    )
    .and_then(Value::as_array)
    .and_then(|a| a.first())
    {
        if let Some(url) = extract_str_by_paths(sample, &[&["video", "uri"], &["video", "url"]]) {
            return Some(VideoOutputRef::Url(url));
        }
        if let Some(b64) = extract_str_by_paths(
            sample,
            &[&["video", "bytesBase64Encoded"], &["video", "data"]],
        ) {
            return Some(VideoOutputRef::Base64(b64));
        }
    }

    // Google Veo 备选形状：response.videos[0] / response.predictions[0]
    for arr_path in [
        &["response", "videos"][..],
        &["response", "predictions"][..],
    ] {
        if let Some(first) = get_by_path(payload, arr_path)
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(url) = extract_str_by_paths(
                first,
                &[&["uri"], &["videoUri"], &["url"], &["video_url"]],
            ) {
                return Some(VideoOutputRef::Url(url));
            }
            if let Some(b64) =
                extract_str_by_paths(first, &[&["bytesBase64Encoded"], &["b64_json"]])
            {
                return Some(VideoOutputRef::Base64(b64));
            }
        }
    }

    // 2. 顶层 / 嵌套 base64 字段兜底
    let b64_paths: &[&[&str]] = &[
        &["b64_json"],
        &["video_base64"],
        &["bytesBase64Encoded"],
        &["data", "b64_json"],
        &["data", "video_base64"],
    ];
    if let Some(b64) = extract_str_by_paths(payload, b64_paths) {
        return Some(VideoOutputRef::Base64(b64));
    }

    None
}

struct ExtractedVideoMetadata {
    width: Option<u32>,
    height: Option<u32>,
    duration_ms: Option<u64>,
}

fn extract_video_metadata(payload: &Value) -> ExtractedVideoMetadata {
    let mut width = extract_u32_by_paths(
        payload,
        &[
            &["width"],
            &["data", "width"],
            &["output", "width"],
            &["video", "width"],
        ],
    );
    let mut height = extract_u32_by_paths(
        payload,
        &[
            &["height"],
            &["data", "height"],
            &["output", "height"],
            &["video", "height"],
        ],
    );

    if width.is_none() || height.is_none() {
        if let Some(size_str) =
            extract_str_by_paths(payload, &[&["size"], &["resolution"], &["data", "size"]])
        {
            if let Some((w, h)) = parse_wxh(size_str) {
                width = Some(w);
                height = Some(h);
            }
        }
    }

    let duration_ms = extract_u64_by_paths(
        payload,
        &[&["duration_ms"], &["durationMs"], &["data", "duration_ms"]],
    )
    .or_else(|| {
        extract_f64_by_paths(
            payload,
            &[
                &["duration"],
                &["seconds"],
                &["duration_seconds"],
                &["durationSeconds"],
                &["data", "duration"],
                &["output", "duration"],
            ],
        )
        .filter(|secs| secs.is_finite() && *secs > 0.0 && *secs <= 3600.0)
        .map(|secs| (secs * 1000.0).round() as u64)
    });

    ExtractedVideoMetadata {
        width,
        height,
        duration_ms,
    }
}

// ──────────────────────────── 通用辅助函数 ────────────────────────────

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn parse_wxh(value: &str) -> Option<(u32, u32)> {
    let cleaned = value.trim();
    let sep = if cleaned.contains('x') {
        'x'
    } else if cleaned.contains('X') {
        'X'
    } else if cleaned.contains('*') {
        '*'
    } else {
        return None;
    };
    let (w, h) = cleaned.split_once(sep)?;
    let width = w.trim().parse::<u32>().ok()?;
    let height = h.trim().parse::<u32>().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

fn resolve_openai_video_size(resolution: Option<&str>, aspect_ratio: Option<&str>) -> Option<String> {
    if let Some(res) = non_empty(resolution) {
        if let Some((w, h)) = parse_wxh(res) {
            return Some(format!("{w}x{h}"));
        }
        let lowered = res.to_ascii_lowercase();
        let ratio = non_empty(aspect_ratio).unwrap_or("16:9");
        let mapped = match (lowered.as_str(), ratio) {
            ("1080p", "9:16") => Some("1080x1920"),
            ("1080p", "1:1") => Some("1080x1080"),
            ("1080p", _) => Some("1920x1080"),
            ("720p", "9:16") => Some("720x1280"),
            ("720p", "1:1") => Some("720x720"),
            ("720p", _) => Some("1280x720"),
            ("480p", "9:16") => Some("480x854"),
            ("480p", "1:1") => Some("480x480"),
            ("480p", _) => Some("854x480"),
            _ => None,
        };
        if let Some(size) = mapped {
            return Some(size.to_owned());
        }
    }
    None
}

fn map_runway_ratio(aspect_ratio: &str) -> String {
    match aspect_ratio.trim() {
        "16:9" => "1280:720".into(),
        "9:16" => "720:1280".into(),
        "1:1" => "960:960".into(),
        "4:3" => "1104:832".into(),
        "3:4" => "832:1104".into(),
        "21:9" => "1584:672".into(),
        other => other.to_owned(),
    }
}

fn validate_base_url(raw: &str, allow_http_loopback: bool) -> Result<reqwest::Url, VideoAdapterError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "渠道 base_url 不能为空",
        ));
    }
    let url = reqwest::Url::parse(trimmed).map_err(|_| {
        VideoAdapterError::new(ApiErrorCode::InvalidRequest, "渠道 base_url 不是合法 URL")
    })?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "渠道 base_url 不得包含凭据或片段，且必须包含主机名",
        ));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if allow_http_loopback && is_loopback_url(&url) => Ok(url),
        "http" => Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "渠道 base_url 必须使用 HTTPS（HTTP 仅在显式开启回环模式且指向本机回环时允许）",
        )),
        _ => Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "渠道 base_url 仅支持 HTTPS 或受控回环 HTTP",
        )),
    }
}

fn is_loopback_url(url: &reqwest::Url) -> bool {
    let Some(host_str) = url.host_str() else {
        return false;
    };
    let bare = host_str
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_str);
    if bare.eq_ignore_ascii_case("localhost") || bare.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn build_api_client(
    base_url: &reqwest::Url,
    total_budget: Duration,
) -> Result<reqwest::Client, VideoAdapterError> {
    let per_call = total_budget.min(Duration::from_millis(MAX_SINGLE_API_CALL_MS));
    let mut builder = reqwest::Client::builder()
        // 绝不自动跟随重定向，防止把 API Key 发给跨源跳转目标
        .redirect(reqwest::redirect::Policy::none())
        .timeout(per_call)
        .connect_timeout(per_call.min(Duration::from_secs(30)));
    // 对回环地址关闭系统代理，避免 Windows 系统代理劫持本机中转或单元测试 mock 端口
    if is_loopback_url(base_url) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|error| {
        VideoAdapterError::new(
            ApiErrorCode::InternalError,
            format!("构造视频 API HTTP 客户端失败：{error}"),
        )
    })
}

fn apply_protocol_headers(
    mut builder: reqwest::RequestBuilder,
    protocol: VideoProtocol,
    ctx: &VideoProviderContext,
    is_submit: bool,
) -> reqwest::RequestBuilder {
    match protocol {
        VideoProtocol::GoogleVeo => {
            builder = builder.header("x-goog-api-key", ctx.api_key.as_str());
        }
        VideoProtocol::Runway => {
            builder = builder
                .bearer_auth(ctx.api_key.as_str())
                .header("X-Runway-Version", RUNWAY_API_VERSION);
        }
        VideoProtocol::DashScopeVideo => {
            builder = builder.bearer_auth(ctx.api_key.as_str());
            if is_submit {
                builder = builder.header("X-DashScope-Async", "enable");
            }
        }
        _ => {
            builder = builder.bearer_auth(ctx.api_key.as_str());
        }
    }
    builder
}

fn join_api_path(base: &reqwest::Url, suffix: &str) -> reqwest::Url {
    let mut url = base.clone();
    let base_path = url.path().trim_end_matches('/');
    let trimmed_suffix = suffix.trim_start_matches('/');
    url.set_path(&format!("{base_path}/{trimmed_suffix}"));
    url.set_query(None);
    url.set_fragment(None);
    url
}

fn strip_google_interactions_suffix(base: &reqwest::Url) -> reqwest::Url {
    let mut url = base.clone();
    let stripped = url
        .path()
        .trim_end_matches('/')
        .strip_suffix("/interactions")
        .map(str::to_owned);
    if let Some(stripped) = stripped {
        url.set_path(&stripped);
    }
    url
}

fn sanitize_url_segment<'a>(value: &'a str, field_name: &str) -> Result<&'a str, VideoAdapterError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("非法的 {field_name} 路径段"),
        ));
    }
    Ok(trimmed)
}

fn sanitize_operation_path(value: &str) -> Result<String, VideoAdapterError> {
    let trimmed = value.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "上游返回的 Google operation 路径不合法",
        ));
    }
    Ok(trimmed.to_owned())
}

fn remaining_call_timeout(deadline: tokio::time::Instant) -> Result<Duration, VideoAdapterError> {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            "云端视频生成总超时预算已耗尽",
        ));
    }
    Ok(deadline
        .saturating_duration_since(now)
        .min(Duration::from_millis(MAX_SINGLE_API_CALL_MS)))
}

async fn read_limited_bytes(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, VideoAdapterError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("上游响应体超过上限 {limit} 字节"),
        ));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("读取上游响应体失败：{error}"),
        )
    })? {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(VideoAdapterError::new(
                ApiErrorCode::UpstreamError,
                format!("上游响应体超过上限 {limit} 字节"),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_json_or_upstream_error(
    response: reqwest::Response,
    protocol: VideoProtocol,
    ctx: &VideoProviderContext,
    stage: &str,
) -> Result<Value, VideoAdapterError> {
    if !response.status().is_success() {
        return Err(map_http_error(response, protocol, ctx, stage).await);
    }
    let body = read_limited_bytes(response, MAX_VIDEO_JSON_BYTES).await?;
    serde_json::from_slice(&body).map_err(|_| {
        VideoAdapterError::new(
            ApiErrorCode::UpstreamError,
            format!("{} 在「{stage}」阶段返回了无法解析的 JSON", protocol.label()),
        )
    })
}

async fn map_http_error(
    response: reqwest::Response,
    protocol: VideoProtocol,
    ctx: &VideoProviderContext,
    stage: &str,
) -> VideoAdapterError {
    let status = response.status();
    let code = match status.as_u16() {
        401 | 403 => ApiErrorCode::Unauthorized,
        429 => ApiErrorCode::RateLimited,
        400 | 422 => ApiErrorCode::InvalidRequest,
        _ => ApiErrorCode::UpstreamError,
    };

    let raw_body = read_limited_bytes(response, MAX_ERROR_BODY_BYTES)
        .await
        .unwrap_or_default();
    let detail = extract_error_summary_from_bytes(&raw_body, ctx);
    let message = if detail.is_empty() {
        format!(
            "{} 在「{stage}」阶段返回 HTTP {}",
            protocol.label(),
            status.as_u16()
        )
    } else {
        format!(
            "{} 在「{stage}」阶段返回 HTTP {}：{detail}",
            protocol.label(),
            status.as_u16()
        )
    };
    VideoAdapterError::new(code, message)
}

fn extract_error_summary_from_bytes(bytes: &[u8], ctx: &VideoProviderContext) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(json) = serde_json::from_slice::<Value>(bytes) {
        if let Some(msg) = extract_failure_message(&json) {
            return sanitize_upstream_message(msg, ctx);
        }
    }
    let text = String::from_utf8_lossy(bytes);
    sanitize_upstream_message(&text, ctx)
}

fn sanitize_upstream_message(raw: &str, ctx: &VideoProviderContext) -> String {
    let redacted = redact_secrets(raw.trim(), &[Some(ctx.api_key.as_str())]);
    let compact: String = redacted
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(320)
        .collect();
    compact.trim().to_owned()
}

fn map_download_error(error: DownloadError, ctx: &VideoProviderContext) -> VideoAdapterError {
    let code = match &error {
        DownloadError::DnsFailed(_) => ApiErrorCode::ServiceUnavailable,
        DownloadError::InvalidUrl(_)
        | DownloadError::BlockedAddress(_)
        | DownloadError::Download(_)
        | DownloadError::TooLarge { .. } => ApiErrorCode::UpstreamError,
    };
    let clean = redact_secrets(&error.to_string(), &[Some(ctx.api_key.as_str())]);
    VideoAdapterError::new(code, format!("下载云端成品视频失败：{clean}"))
}

fn merge_video_extra_body(
    body: &mut Value,
    extra: Option<&Value>,
) -> Result<(), VideoAdapterError> {
    let Some(extra_val) = extra else {
        return Ok(());
    };
    let object = extra_val.as_object().ok_or_else(|| {
        VideoAdapterError::new(ApiErrorCode::InvalidRequest, "extraBody 必须是 JSON 对象")
    })?;
    validate_extra_object(object)?;
    if let Some(target) = body.as_object_mut() {
        for (key, value) in object {
            target.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn merge_video_extra_body_nested_parameters(
    body: &mut Value,
    extra: Option<&Value>,
) -> Result<(), VideoAdapterError> {
    let Some(extra_val) = extra else {
        return Ok(());
    };
    let object = extra_val.as_object().ok_or_else(|| {
        VideoAdapterError::new(ApiErrorCode::InvalidRequest, "extraBody 必须是 JSON 对象")
    })?;
    validate_extra_object(object)?;
    for (key, value) in object {
        if key == "parameters" {
            if let (Some(dst), Some(src)) = (
                body.get_mut("parameters").and_then(Value::as_object_mut),
                value.as_object(),
            ) {
                for (pk, pv) in src {
                    dst.insert(pk.clone(), pv.clone());
                }
                continue;
            }
        }
        if let Some(target) = body.as_object_mut() {
            target.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn validate_extra_object(
    object: &serde_json::Map<String, Value>,
) -> Result<(), VideoAdapterError> {
    let encoded = serde_json::to_vec(object).map_err(|_| {
        VideoAdapterError::new(ApiErrorCode::InvalidRequest, "extraBody 不是合法 JSON")
    })?;
    if encoded.len() > MAX_EXTRA_BODY_BYTES {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "extraBody 体积超过 64 KiB 上限",
        ));
    }
    for (key, value) in object {
        check_no_credential_key(key)?;
        check_no_credential_in_value(value)?;
    }
    Ok(())
}

fn check_no_credential_key(key: &str) -> Result<(), VideoAdapterError> {
    let normalized: String = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    const FORBIDDEN: &[&str] = &[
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
    if FORBIDDEN.iter().any(|part| normalized.contains(part)) {
        return Err(VideoAdapterError::new(
            ApiErrorCode::InvalidRequest,
            "extraBody 不允许包含凭据类敏感字段",
        ));
    }
    Ok(())
}

fn check_no_credential_in_value(value: &Value) -> Result<(), VideoAdapterError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                check_no_credential_key(k)?;
                check_no_credential_in_value(v)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                check_no_credential_in_value(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn get_by_path<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = root;
    for segment in path {
        current = current.get(*segment)?;
    }
    Some(current)
}

fn extract_str_by_paths<'a>(root: &'a Value, paths: &[&[&str]]) -> Option<&'a str> {
    for path in paths {
        if let Some(text) = get_by_path(root, path)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(text);
        }
    }
    None
}

fn extract_u32_by_paths(root: &Value, paths: &[&[&str]]) -> Option<u32> {
    for path in paths {
        if let Some(n) = get_by_path(root, path)
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
        {
            return Some(n);
        }
    }
    None
}

fn extract_u64_by_paths(root: &Value, paths: &[&[&str]]) -> Option<u64> {
    for path in paths {
        if let Some(n) = get_by_path(root, path).and_then(Value::as_u64).filter(|v| *v > 0) {
            return Some(n);
        }
    }
    None
}

fn extract_f64_by_paths(root: &Value, paths: &[&[&str]]) -> Option<f64> {
    for path in paths {
        let Some(val) = get_by_path(root, path) else {
            continue;
        };
        if let Some(n) = val.as_f64() {
            return Some(n);
        }
        if let Some(text) = val.as_str() {
            if let Ok(n) = text.trim().parse::<f64>() {
                return Some(n);
            }
        }
    }
    None
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const FAST_SCHEDULE: PollSchedule = PollSchedule {
        initial_ms: 10,
        max_ms: 25,
    };

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        headers: String,
        body: Vec<u8>,
    }

    impl RecordedRequest {
        fn json_body(&self) -> Value {
            serde_json::from_slice(&self.body).expect("请求体应为合法 JSON")
        }
    }

    #[derive(Clone)]
    struct MockReply {
        status: u16,
        content_type: &'static str,
        body: Vec<u8>,
    }

    impl MockReply {
        fn json(status: u16, value: Value) -> Self {
            Self {
                status,
                content_type: "application/json",
                body: value.to_string().into_bytes(),
            }
        }

        fn binary(status: u16, content_type: &'static str, bytes: Vec<u8>) -> Self {
            Self {
                status,
                content_type,
                body: bytes,
            }
        }
    }

    async fn read_http_request(stream: &mut TcpStream) -> RecordedRequest {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "连接在完整 HTTP 请求头到达前关闭");
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_length = head_str
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);

        while raw.len() < header_end + content_length {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }

        let first_line = head_str.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_owned();
        let path = parts.next().unwrap_or("").to_owned();

        RecordedRequest {
            method,
            path,
            headers: head_str.to_ascii_lowercase(),
            body: raw[header_end..header_end + content_length].to_vec(),
        }
    }

    async fn spawn_mock_server<F>(
        expected_requests: usize,
        handler: F,
    ) -> (
        String,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(usize, &RecordedRequest, &str) -> MockReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_origin = format!("http://{addr}");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = Arc::clone(&recorded);
        let origin_clone = base_origin.clone();

        let handle = tokio::spawn(async move {
            for idx in 0..expected_requests {
                let (mut socket, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut socket).await;
                let reply = handler(idx, &req, &origin_clone);
                recorded_clone.lock().unwrap().push(req);
                let head = format!(
                    "HTTP/1.1 {} MOCK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reply.content_type,
                    reply.body.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&reply.body).await.unwrap();
            }
        });

        (format!("{base_origin}/v1"), recorded, handle)
    }

    fn sample_mp4_bytes() -> Vec<u8> {
        let mut data = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
        data.extend_from_slice(&[0x42u8; 2048]);
        data
    }

    fn sample_webm_bytes() -> Vec<u8> {
        let mut data = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81];
        data.extend_from_slice(&[0x33u8; 1024]);
        data
    }

    fn sample_frame() -> VideoFrameInput {
        VideoFrameInput {
            media_type: "image/png".into(),
            bytes: b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec(),
        }
    }

    fn base_request(prompt: &str) -> VideoGenerateRequest {
        VideoGenerateRequest {
            profile_id: "video-profile".into(),
            model: None,
            prompt: prompt.into(),
            negative_prompt: None,
            duration_seconds: Some(5),
            aspect_ratio: Some("16:9".into()),
            resolution: Some("720p".into()),
            fps: Some(24),
            first_frame_job_id: None,
            first_frame_asset_id: None,
            last_frame_job_id: None,
            last_frame_asset_id: None,
            generate_audio: Some(true),
            seed: Some(42),
            protocol: Some(VideoProtocol::Auto),
            extra_body: None,
            attach_to_project_id: None,
        }
    }

    fn temp_video_path(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "studio-video-adapter-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        let file = dir.join("output.mp4");
        (dir, file)
    }

    fn assert_send<T: Send>(value: T) -> T {
        value
    }

    #[test]
    fn resolve_protocol_detects_all_vendor_models_and_respects_explicit_override() {
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "sora-2-pro"),
            VideoProtocol::OpenAiVideos
        );
        assert_eq!(
            resolve_protocol(Some(VideoProtocol::Auto), Provider::OpenAiCompat, "veo-3.0-generate-preview"),
            VideoProtocol::GoogleVeo
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "kling-v2-master"),
            VideoProtocol::Kling
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "runway-gen4-turbo"),
            VideoProtocol::Runway
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "gen3a_turbo"),
            VideoProtocol::Runway
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "wan2.1-t2v-plus"),
            VideoProtocol::DashScopeVideo
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "dashscope-video-v1"),
            VideoProtocol::DashScopeVideo
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "doubao-seedance-1-0-pro"),
            VideoProtocol::SeedanceArk
        );
        assert_eq!(
            resolve_protocol(None, Provider::OpenAiCompat, "luma-ray-2"),
            VideoProtocol::CompatVideoGenerations
        );
        // Provider 兜底
        assert_eq!(
            resolve_protocol(None, Provider::OpenAi, "custom-video"),
            VideoProtocol::OpenAiVideos
        );
        assert_eq!(
            resolve_protocol(None, Provider::Google, "custom-video"),
            VideoProtocol::GoogleVeo
        );
        assert_eq!(
            resolve_protocol(None, Provider::DashScope, "custom-video"),
            VideoProtocol::DashScopeVideo
        );
        assert_eq!(
            resolve_protocol(None, Provider::Seedream, "custom-video"),
            VideoProtocol::SeedanceArk
        );
        // 显式指定协议高于自动推导
        assert_eq!(
            resolve_protocol(
                Some(VideoProtocol::CompatVideoGenerations),
                Provider::OpenAi,
                "sora-2"
            ),
            VideoProtocol::CompatVideoGenerations
        );
    }

    #[test]
    fn zeroizing_redacts_debug_output_and_erases_on_drop() {
        let mut raw = String::from("EXAMPLE-top-secret-key-9999");
        raw.zeroize();
        assert!(raw.is_empty());

        let wrapped = Zeroizing::new("EXAMPLE-top-secret-key-9999".to_owned());
        assert_eq!(wrapped.as_str(), "EXAMPLE-top-secret-key-9999");
        let debug_text = format!("{wrapped:?}");
        assert_eq!(debug_text, "Zeroizing([REDACTED])");
        assert!(!debug_text.contains("EXAMPLE-top-secret"));
    }

    #[tokio::test]
    async fn openai_videos_async_submit_poll_and_content_binary_download() {
        let mp4 = sample_mp4_bytes();
        let mp4_for_server = mp4.clone();

        // 预期 4 个请求：POST /v1/videos -> GET /v1/videos/vid_123 (in_progress)
        // -> GET /v1/videos/vid_123 (completed 无外链) -> GET /v1/videos/vid_123/content
        let (base_url, recorded, server) = spawn_mock_server(4, move |idx, _req, _origin| match idx {
            0 => MockReply::json(
                200,
                json!({ "id": "vid_123", "status": "queued", "progress": 12 }),
            ),
            1 => MockReply::json(
                200,
                json!({ "id": "vid_123", "status": "in_progress", "progress": 64 }),
            ),
            2 => MockReply::json(
                200,
                json!({
                    "id": "vid_123",
                    "status": "completed",
                    "progress": 100,
                    "size": "1280x720",
                    "seconds": 5
                }),
            ),
            3 => MockReply::binary(200, "video/mp4", mp4_for_server.clone()),
            _ => unreachable!(),
        })
        .await;

        let ctx = VideoProviderContext {
            provider: Provider::OpenAi,
            base_url,
            api_key: Zeroizing::new("EXAMPLE-openai-video-key".into()),
            model: "sora-2".into(),
            timeout_ms: 15_000,
            allow_http_loopback: true,
        };
        let req = base_request("一只橘猫在雨夜霓虹街头漫步");
        let (dir, dest) = temp_video_path("openai");
        let progress_log = Arc::new(Mutex::new(Vec::<(u8, Option<String>)>::new()));
        let progress_capture = Arc::clone(&progress_log);

        let first_frame = sample_frame();
        let fut = generate_cloud_video_with_schedule(
            &ctx,
            &req,
            Some(&first_frame),
            None,
            &dest,
            move |pct, job_id| {
                progress_capture
                    .lock()
                    .unwrap()
                    .push((pct, job_id.map(str::to_owned)));
            },
            FAST_SCHEDULE,
        );
        let outcome = assert_send(fut).await.unwrap();
        server.await.unwrap();

        assert_eq!(outcome.media_type, "video/mp4");
        assert_eq!(outcome.bytes, mp4.len() as u64);
        assert_eq!(outcome.upstream_job_id.as_deref(), Some("vid_123"));
        assert_eq!(outcome.width, Some(1280));
        assert_eq!(outcome.height, Some(720));
        assert_eq!(outcome.duration_ms, Some(5000));
        assert_eq!(fs::read(&dest).unwrap(), mp4);

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/videos");
        assert!(reqs[0].headers.contains("authorization: bearer example-openai-video-key"));
        let submit_json = reqs[0].json_body();
        assert_eq!(submit_json["model"], "sora-2");
        assert_eq!(submit_json["seconds"], 5);
        assert_eq!(submit_json["size"], "1280x720");
        assert!(submit_json["input_reference"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        assert_eq!(reqs[1].method, "GET");
        assert_eq!(reqs[1].path, "/v1/videos/vid_123");
        assert_eq!(reqs[3].method, "GET");
        assert_eq!(reqs[3].path, "/v1/videos/vid_123/content");
        assert!(reqs[3].headers.contains("authorization: bearer example-openai-video-key"));

        let events = progress_log.lock().unwrap();
        assert!(events.iter().any(|(pct, id)| *pct == 64 && id.as_deref() == Some("vid_123")));
        assert_eq!(events.last().map(|(pct, _)| *pct), Some(100));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn compat_video_generations_supports_both_sync_and_async_paths() {
        // 1) 同步直出路径：POST /v1/video/generations 直接返回 data[0].url
        let webm = sample_webm_bytes();
        let webm_for_server = webm.clone();
        let (base_url, recorded_sync, server_sync) =
            spawn_mock_server(2, move |idx, _req, origin| match idx {
                0 => MockReply::json(
                    200,
                    json!({
                        "data": [{ "url": format!("{origin}/files/sync.webm") }],
                        "width": 1024,
                        "height": 576,
                        "duration": 4.5
                    }),
                ),
                1 => MockReply::binary(200, "video/webm", webm_for_server.clone()),
                _ => unreachable!(),
            })
            .await;

        let ctx = VideoProviderContext {
            provider: Provider::OpenAiCompat,
            base_url,
            api_key: Zeroizing::new("EXAMPLE-compat-key".into()),
            model: "luma-ray-2".into(),
            timeout_ms: 15_000,
            allow_http_loopback: true,
        };
        let mut req = base_request("晨雾中的江南竹林航拍");
        req.extra_body = Some(json!({ "motion_bucket_id": 127 }));
        let (dir_sync, dest_sync) = temp_video_path("compat-sync");

        let outcome_sync = generate_cloud_video_with_schedule(
            &ctx,
            &req,
            Some(&sample_frame()),
            Some(&sample_frame()),
            &dest_sync,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap();
        server_sync.await.unwrap();

        assert_eq!(outcome_sync.media_type, "video/webm");
        assert_eq!(outcome_sync.bytes, webm.len() as u64);
        assert_eq!(outcome_sync.width, Some(1024));
        assert_eq!(outcome_sync.height, Some(576));
        assert_eq!(outcome_sync.duration_ms, Some(4500));
        assert_eq!(fs::read(&dest_sync).unwrap(), webm);

        let sync_reqs = recorded_sync.lock().unwrap();
        assert_eq!(sync_reqs[0].path, "/v1/video/generations");
        let sync_body = sync_reqs[0].json_body();
        assert_eq!(sync_body["motion_bucket_id"], 127);
        assert!(sync_body["first_frame_image"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert!(sync_body["last_frame_image"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        let _ = fs::remove_dir_all(&dir_sync);

        // 2) 异步轮询路径（含 404 回退到 /tasks/{id}）：
        // POST /v1/video/generations -> GET /v1/video/generations/task_99 (404)
        // -> GET /v1/tasks/task_99 (processing) -> GET /v1/tasks/task_99 (succeeded + video_url)
        // -> GET /files/async.mp4
        let mp4 = sample_mp4_bytes();
        let mp4_for_server = mp4.clone();
        let (base_url_async, recorded_async, server_async) =
            spawn_mock_server(5, move |idx, _req, origin| match idx {
                0 => MockReply::json(200, json!({ "data": { "task_id": "task_99" } })),
                1 => MockReply::json(404, json!({ "error": { "message": "not found" } })),
                2 => MockReply::json(200, json!({ "status": "processing", "progress": "50%" })),
                3 => MockReply::json(
                    200,
                    json!({
                        "status": "succeeded",
                        "video_url": format!("{origin}/files/async.mp4")
                    }),
                ),
                4 => MockReply::binary(200, "application/octet-stream", mp4_for_server.clone()),
                _ => unreachable!(),
            })
            .await;

        let ctx_async = VideoProviderContext {
            base_url: base_url_async,
            ..ctx
        };
        let (dir_async, dest_async) = temp_video_path("compat-async");
        let outcome_async = generate_cloud_video_with_schedule(
            &ctx_async,
            &base_request("雪山延时摄影"),
            None,
            None,
            &dest_async,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap();
        server_async.await.unwrap();

        assert_eq!(outcome_async.media_type, "video/mp4");
        assert_eq!(outcome_async.upstream_job_id.as_deref(), Some("task_99"));
        assert_eq!(fs::read(&dest_async).unwrap(), mp4);

        let async_reqs = recorded_async.lock().unwrap();
        assert_eq!(async_reqs[1].path, "/v1/video/generations/task_99");
        assert_eq!(async_reqs[2].path, "/v1/tasks/task_99");
        let _ = fs::remove_dir_all(&dir_async);
    }

    #[tokio::test]
    async fn google_veo_strips_interactions_polls_lro_and_decodes_base64_video() {
        let mp4 = sample_mp4_bytes();
        let encoded_mp4 = BASE64.encode(&mp4);

        let (base_url, recorded, server) =
            spawn_mock_server(3, move |idx, _req, _origin| match idx {
                0 => MockReply::json(
                    200,
                    json!({
                        "name": "models/veo-3.0-generate-preview/operations/op-7788",
                        "done": false
                    }),
                ),
                1 => MockReply::json(
                    200,
                    json!({
                        "name": "models/veo-3.0-generate-preview/operations/op-7788",
                        "done": false,
                        "metadata": { "progressPercent": 70 }
                    }),
                ),
                2 => MockReply::json(
                    200,
                    json!({
                        "name": "models/veo-3.0-generate-preview/operations/op-7788",
                        "done": true,
                        "response": {
                            "generateVideoResponse": {
                                "generatedSamples": [{
                                    "video": {
                                        "bytesBase64Encoded": encoded_mp4
                                    }
                                }]
                            }
                        }
                    }),
                ),
                _ => unreachable!(),
            })
            .await;

        // 模拟复用现有 Gemini 配置（末尾带 /interactions）
        let ctx = VideoProviderContext {
            provider: Provider::Google,
            base_url: format!("{base_url}/interactions"),
            api_key: Zeroizing::new("EXAMPLE-veo-google-key".into()),
            model: "veo-3.0-generate-preview".into(),
            timeout_ms: 15_000,
            allow_http_loopback: true,
        };
        let (dir, dest) = temp_video_path("veo");

        let outcome = generate_cloud_video_with_schedule(
            &ctx,
            &base_request("水墨山水画卷缓缓展开"),
            Some(&sample_frame()),
            None,
            &dest,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(outcome.media_type, "video/mp4");
        assert_eq!(outcome.bytes, mp4.len() as u64);
        assert_eq!(
            outcome.upstream_job_id.as_deref(),
            Some("models/veo-3.0-generate-preview/operations/op-7788")
        );
        assert_eq!(fs::read(&dest).unwrap(), mp4);

        let reqs = recorded.lock().unwrap();
        assert_eq!(
            reqs[0].path,
            "/v1/models/veo-3.0-generate-preview:predictLongRunning"
        );
        assert!(reqs[0].headers.contains("x-goog-api-key: example-veo-google-key"));
        assert!(!reqs[0].headers.contains("authorization:"));
        assert_eq!(
            reqs[1].path,
            "/v1/models/veo-3.0-generate-preview/operations/op-7788"
        );
        let submit_body = reqs[0].json_body();
        assert_eq!(submit_body["parameters"]["aspectRatio"], "16:9");
        assert_eq!(submit_body["parameters"]["durationSeconds"], 5);
        assert!(submit_body["instances"][0]["image"]["bytesBase64Encoded"].is_string());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dashscope_kling_runway_and_seedance_protocols_execute_end_to_end() {
        let mp4 = sample_mp4_bytes();

        // DashScope
        {
            let mp4_srv = mp4.clone();
            let (base_url, recorded, server) =
                spawn_mock_server(3, move |idx, _req, origin| match idx {
                    0 => MockReply::json(200, json!({ "output": { "task_id": "ds_1", "task_status": "PENDING" } })),
                    1 => MockReply::json(200, json!({ "output": { "task_id": "ds_1", "task_status": "SUCCEEDED", "video_url": format!("{origin}/ds.mp4") } })),
                    2 => MockReply::binary(200, "video/mp4", mp4_srv.clone()),
                    _ => unreachable!(),
                })
                .await;
            let ctx = VideoProviderContext {
                provider: Provider::DashScope,
                base_url,
                api_key: Zeroizing::new("EXAMPLE-ds-key".into()),
                model: "wan2.1-t2v-plus".into(),
                timeout_ms: 15_000,
                allow_http_loopback: true,
            };
            let (dir, dest) = temp_video_path("dashscope");
            let outcome = generate_cloud_video_with_schedule(
                &ctx,
                &base_request("万相云海"),
                None,
                None,
                &dest,
                |_, _| {},
                FAST_SCHEDULE,
            )
            .await
            .unwrap();
            server.await.unwrap();
            assert_eq!(outcome.upstream_job_id.as_deref(), Some("ds_1"));
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs[0].path, "/v1/services/aigc/video-generation/video-synthesis");
            assert!(reqs[0].headers.contains("x-dashscope-async: enable"));
            assert_eq!(reqs[1].path, "/v1/tasks/ds_1");
            let _ = fs::remove_dir_all(&dir);
        }

        // Runway（浮点进度 0.5 -> 50 + X-Runway-Version 头）
        {
            let mp4_srv = mp4.clone();
            let (base_url, recorded, server) =
                spawn_mock_server(4, move |idx, _req, origin| match idx {
                    0 => MockReply::json(200, json!({ "id": "rw_7" })),
                    1 => MockReply::json(200, json!({ "id": "rw_7", "status": "RUNNING", "progress": 0.5 })),
                    2 => MockReply::json(200, json!({ "id": "rw_7", "status": "SUCCEEDED", "output": [format!("{origin}/rw.mp4")] })),
                    3 => MockReply::binary(200, "video/mp4", mp4_srv.clone()),
                    _ => unreachable!(),
                })
                .await;
            let ctx = VideoProviderContext {
                provider: Provider::OpenAiCompat,
                base_url,
                api_key: Zeroizing::new("EXAMPLE-rw-key".into()),
                model: "gen4_turbo".into(),
                timeout_ms: 15_000,
                allow_http_loopback: true,
            };
            let (dir, dest) = temp_video_path("runway");
            let seen_50 = Arc::new(Mutex::new(false));
            let seen_50_cb = Arc::clone(&seen_50);
            let outcome = generate_cloud_video_with_schedule(
                &ctx,
                &base_request("赛博朋克都市霓虹"),
                Some(&sample_frame()),
                None,
                &dest,
                move |pct, _| {
                    if pct == 50 {
                        *seen_50_cb.lock().unwrap() = true;
                    }
                },
                FAST_SCHEDULE,
            )
            .await
            .unwrap();
            server.await.unwrap();
            assert_eq!(outcome.upstream_job_id.as_deref(), Some("rw_7"));
            assert!(*seen_50.lock().unwrap(), "Runway 浮点进度 0.5 应转换为 50%");
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs[0].path, "/v1/image_to_video");
            assert!(reqs[0].headers.contains("x-runway-version: 2024-11-06"));
            assert_eq!(reqs[1].path, "/v1/tasks/rw_7");
            let _ = fs::remove_dir_all(&dir);
        }

        // Kling + Seedance Ark
        {
            let mp4_srv = mp4.clone();
            let (base_url, recorded, server) =
                spawn_mock_server(3, move |idx, _req, origin| match idx {
                    0 => MockReply::json(200, json!({ "code": 0, "data": { "task_id": "kl_3", "task_status": "submitted" } })),
                    1 => MockReply::json(200, json!({ "code": 0, "data": { "task_id": "kl_3", "task_status": "succeed", "task_result": { "videos": [{ "url": format!("{origin}/kl.mp4") }] } } })),
                    2 => MockReply::binary(200, "video/mp4", mp4_srv.clone()),
                    _ => unreachable!(),
                })
                .await;
            let ctx = VideoProviderContext {
                provider: Provider::OpenAiCompat,
                base_url,
                api_key: Zeroizing::new("EXAMPLE-kl-key".into()),
                model: "kling-v2-master".into(),
                timeout_ms: 15_000,
                allow_http_loopback: true,
            };
            let (dir, dest) = temp_video_path("kling");
            let outcome = generate_cloud_video_with_schedule(
                &ctx,
                &base_request("竹叶微风"),
                None,
                None,
                &dest,
                |_, _| {},
                FAST_SCHEDULE,
            )
            .await
            .unwrap();
            server.await.unwrap();
            assert_eq!(outcome.upstream_job_id.as_deref(), Some("kl_3"));
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs[0].path, "/v1/videos/text2video");
            assert_eq!(reqs[1].path, "/v1/videos/text2video/kl_3");
            let _ = fs::remove_dir_all(&dir);
        }

        {
            let mp4_srv = mp4.clone();
            let (base_url, recorded, server) =
                spawn_mock_server(3, move |idx, _req, origin| match idx {
                    0 => MockReply::json(200, json!({ "id": "ark_8", "status": "queued" })),
                    1 => MockReply::json(200, json!({ "id": "ark_8", "status": "succeeded", "content": { "video_url": format!("{origin}/ark.mp4") } })),
                    2 => MockReply::binary(200, "video/mp4", mp4_srv.clone()),
                    _ => unreachable!(),
                })
                .await;
            let ctx = VideoProviderContext {
                provider: Provider::Seedream,
                base_url,
                api_key: Zeroizing::new("EXAMPLE-ark-key".into()),
                model: "doubao-seedance-1-0-pro".into(),
                timeout_ms: 15_000,
                allow_http_loopback: true,
            };
            let (dir, dest) = temp_video_path("seedance");
            let outcome = generate_cloud_video_with_schedule(
                &ctx,
                &base_request("星河浩瀚"),
                Some(&sample_frame()),
                None,
                &dest,
                |_, _| {},
                FAST_SCHEDULE,
            )
            .await
            .unwrap();
            server.await.unwrap();
            assert_eq!(outcome.upstream_job_id.as_deref(), Some("ark_8"));
            let reqs = recorded.lock().unwrap();
            assert_eq!(reqs[0].path, "/v1/contents/generations/tasks");
            assert_eq!(reqs[1].path, "/v1/contents/generations/tasks/ark_8");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn upstream_failures_propagate_redacted_errors_without_retrying_submit() {
        // 1) Submit 阶段 500 绝不重试，且脱敏回显密钥
        let secret = "EXAMPLE-secret-video-key-8888";
        let secret_for_srv = secret.to_owned();
        let (base_url, recorded, server) = spawn_mock_server(1, move |_idx, _req, _origin| {
            MockReply::json(
                500,
                json!({
                    "error": {
                        "message": format!("upstream gateway crashed while using {secret_for_srv}")
                    }
                }),
            )
        })
        .await;

        let ctx = VideoProviderContext {
            provider: Provider::OpenAi,
            base_url,
            api_key: Zeroizing::new(secret.into()),
            model: "sora-2".into(),
            timeout_ms: 10_000,
            allow_http_loopback: true,
        };
        let (dir, dest) = temp_video_path("submit-fail");
        let err = generate_cloud_video_with_schedule(
            &ctx,
            &base_request("测试错误透传"),
            None,
            None,
            &dest,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap_err();
        server.await.unwrap();

        assert_eq!(err.code, ApiErrorCode::UpstreamError);
        assert!(err.message.contains("500"));
        assert!(err.message.contains("[REDACTED]"));
        assert!(
            !err.message.contains(secret),
            "错误消息绝对不能泄漏 API Key：{}",
            err.message
        );
        // 严格只发了 1 次 Submit，绝不重复扣费
        assert_eq!(recorded.lock().unwrap().len(), 1);
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);

        // 2) 异步轮询阶段任务变为 failed 时透传失败原因
        let (base_url_2, _recorded_2, server_2) =
            spawn_mock_server(2, move |idx, _req, _origin| match idx {
                0 => MockReply::json(200, json!({ "id": "vid_fail", "status": "queued" })),
                1 => MockReply::json(
                    200,
                    json!({
                        "id": "vid_fail",
                        "status": "failed",
                        "error": { "message": "content policy violation: unsafe prompt" }
                    }),
                ),
                _ => unreachable!(),
            })
            .await;

        let ctx_2 = VideoProviderContext {
            base_url: base_url_2,
            ..ctx
        };
        let (dir_2, dest_2) = temp_video_path("poll-fail");
        let err_2 = generate_cloud_video_with_schedule(
            &ctx_2,
            &base_request("测试轮询失败"),
            None,
            None,
            &dest_2,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap_err();
        server_2.await.unwrap();

        assert_eq!(err_2.code, ApiErrorCode::UpstreamError);
        assert!(
            err_2.message.contains("content policy violation"),
            "应透传上游任务失败原因，实际：{}",
            err_2.message
        );
        assert!(!dest_2.exists());
        let _ = fs::remove_dir_all(&dir_2);

        // 3) HTTP 429 映射 RateLimited、HTTP 401 映射 Unauthorized
        let (base_url_3, _recorded_3, server_3) =
            spawn_mock_server(2, move |idx, _req, _origin| match idx {
                0 => MockReply::json(429, json!({ "error": { "message": "rate limit exceeded" } })),
                1 => MockReply::json(401, json!({ "error": { "message": "invalid api key" } })),
                _ => unreachable!(),
            })
            .await;

        let ctx_3 = VideoProviderContext {
            base_url: base_url_3,
            ..ctx_2
        };
        let (dir_3, dest_3) = temp_video_path("http-codes");
        let rate_err = generate_cloud_video_with_schedule(
            &ctx_3,
            &base_request("测试限流"),
            None,
            None,
            &dest_3,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap_err();
        assert_eq!(rate_err.code, ApiErrorCode::RateLimited);
        let auth_err = generate_cloud_video_with_schedule(
            &ctx_3,
            &base_request("测试鉴权失败"),
            None,
            None,
            &dest_3,
            |_, _| {},
            FAST_SCHEDULE,
        )
        .await
        .unwrap_err();
        server_3.await.unwrap();
        assert_eq!(auth_err.code, ApiErrorCode::Unauthorized);
        let _ = fs::remove_dir_all(&dir_3);
    }
}
