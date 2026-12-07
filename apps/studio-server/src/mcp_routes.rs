//! MCP · HTTP 腿（Streamable HTTP 的最小子集：POST /mcp，响应 application/json）。
//!
//! ★ 为什么 Core 自己也说 MCP：
//!   stdio 腿（adapters/mcp/stdio.mjs）要求宿主能 spawn 子进程。网页版、远程、沙箱宿主不能，
//!   它们只认 HTTP。和 agent-soul v4 一样的判据：「换一个宿主，改动量应该是填一个地址」。
//!
//! ★ 边界与 `/api/v1/agent/*` 完全相同（挂在同一个 authorize_agent 守卫下：强校验真实回环 ConnectInfo、拒 Origin / cross-site 与非回环 Host；写/执行请求在配置 STUDIO_AGENT_TOKEN 或本机 agent-token 文件时需提供恒定时间令牌）：
//!   - 不写渠道、不碰密钥 —— 工具面里根本没有那类工具；
//!   - 本机路径一律不读 —— HTTP 请求能让 Core 读任意文件，就是一个文件读取原语。
//!     参考图只收图库作品 {jobId, assetId}；要用本机文件请走 stdio 腿。
//!
//! ★ 工具面只有一份：`adapters/mcp/tools.json`，这里 include_str!，stdio 腿 import 同一个文件。
//!
//! 实现方式：**直接调用已有的路由处理函数**（它们就是普通 async fn），
//!   而不是在这里重写一遍校验 —— 校验只该有一处，否则两条路迟早给出不同的答案。

use super::*;
use axum::body::Bytes;
use serde_json::{Value, json};
use studio_api::{ImageEditMetadata, JobState};

const TOOLS_JSON: &str = include_str!("../../../adapters/mcp/tools.json");
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_PREVIEWS: usize = 4;
const PREVIEW_EDGE: u32 = 768;
const MAX_REFERENCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REFERENCE_TOTAL: usize = 48 * 1024 * 1024;
const MAX_TOOL_TEXT_BYTES: usize = 60_000;
const MAX_JSONRPC_BATCH: usize = 32;
const TRUNCATION_HINT: &str = "内容较长已精简大字段，请按 id 单独查询";

pub(crate) fn tool_definitions() -> Value {
    serde_json::from_str(TOOLS_JSON).unwrap_or_else(|_| json!([]))
}

#[derive(Debug)]
struct ToolError {
    code: String,
    message: String,
}

impl ToolError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into() }
    }
}

impl From<HttpApiError> for ToolError {
    fn from(error: HttpApiError) -> Self {
        let code = serde_json::to_value(&error.error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal_error".to_owned());
        Self { code, message: error.error.message }
    }
}

impl From<video_routes::HttpApiError> for ToolError {
    fn from(error: video_routes::HttpApiError) -> Self {
        let code = serde_json::to_value(&error.error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal_error".to_owned());
        Self { code, message: error.error.message }
    }
}

impl From<midi_routes::HttpApiError> for ToolError {
    fn from(error: midi_routes::HttpApiError) -> Self {
        let code = serde_json::to_value(&error.error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal_error".to_owned());
        Self { code, message: error.error.message }
    }
}

impl From<storyboard_routes::HttpApiError> for ToolError {
    fn from(error: storyboard_routes::HttpApiError) -> Self {
        let code = serde_json::to_value(&error.error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal_error".to_owned());
        Self { code, message: error.error.message }
    }
}

impl From<rig_routes::HttpApiError> for ToolError {
    fn from(error: rig_routes::HttpApiError) -> Self {
        let code = serde_json::to_value(&error.error.code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "internal_error".to_owned());
        Self { code, message: error.error.message }
    }
}

fn map_rig_service_tool_error(error: rig_routes::RigServiceError) -> ToolError {
    ToolError::from(rig_routes::map_rig_error(error, Uuid::new_v4()))
}

fn parse_rig_id(args: &Value, key: &str) -> Result<String, ToolError> {
    let raw = required(args, key)?;
    rig_routes::validate_identifier(raw, key)
        .map_err(|message| ToolError::new("invalid_request", message))
}

fn map_storyboard_service_tool_error(
    error: studio_core::storyboard_service::StoryboardServiceError,
) -> ToolError {
    ToolError::from(storyboard_routes::map_storyboard_error(error, Uuid::new_v4()))
}

fn parse_storyboard_id(args: &Value, key: &str) -> Result<String, ToolError> {
    let raw = required(args, key)?;
    storyboard_routes::validate_identifier(raw, key)
        .map_err(|message| ToolError::new("invalid_request", message))
}

fn map_midi_service_tool_error(error: midi_routes::MidiServiceError) -> ToolError {
    match error {
        midi_routes::MidiServiceError::NotFound(message) => ToolError::new(
            "job_not_found",
            if message.trim().is_empty() {
                "MIDI resource was not found".to_owned()
            } else {
                message
            },
        ),
        midi_routes::MidiServiceError::InvalidRequest(message) => ToolError::new(
            "invalid_request",
            if message.trim().is_empty() {
                "MIDI request is invalid".to_owned()
            } else {
                message
            },
        ),
        midi_routes::MidiServiceError::Io(_)
        | midi_routes::MidiServiceError::Db(_)
        | midi_routes::MidiServiceError::Json(_) => {
            ToolError::new("internal_error", "MIDI service operation failed")
        }
    }
}

fn parse_midi_project_id(args: &Value) -> Result<String, ToolError> {
    let raw = required(args, "projectId")?;
    midi_routes::validate_identifier(raw, "projectId")
        .map_err(|message| ToolError::new("invalid_request", message))
}

fn map_video_service_tool_error(error: video_routes::VideoServiceError) -> ToolError {
    let code = match &error {
        video_routes::VideoServiceError::ProjectNotFound
        | video_routes::VideoServiceError::MediaNotFound
        | video_routes::VideoServiceError::AssetNotFound
        | video_routes::VideoServiceError::ExportJobNotFound => "job_not_found",
        video_routes::VideoServiceError::InvalidRequest(_)
        | video_routes::VideoServiceError::InvalidMedia
        | video_routes::VideoServiceError::IdempotencyConflict => "invalid_request",
        video_routes::VideoServiceError::ToolUnavailable => "unsupported_capability",
        video_routes::VideoServiceError::ToolTimeout
        | video_routes::VideoServiceError::ToolFailed(_)
        | video_routes::VideoServiceError::EmptyOutput => "upstream_error",
        video_routes::VideoServiceError::Io(_)
        | video_routes::VideoServiceError::Storage(_)
        | video_routes::VideoServiceError::Json(_)
        | video_routes::VideoServiceError::Lock => "internal_error",
    };
    ToolError::new(code, error.to_string())
}

fn parse_canvas_session(args: &Value) -> Result<String, ToolError> {
    let Some(raw) = args.get("session") else {
        return Ok("default".to_owned());
    };
    if raw.is_null() {
        return Ok("default".to_owned());
    }
    let Some(text) = raw.as_str() else {
        return Err(ToolError::new("invalid_request", "session 必须是字符串"));
    };
    let session = text.trim();
    let valid = !session.is_empty()
        && session.len() <= 128
        && session != "."
        && session != ".."
        && !session.contains("..")
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(ToolError::new(
            "invalid_request",
            "session 不合法：必须为 1-128 字符，仅允许字母、数字、-、_、. 且不能包含 ..",
        ));
    }
    Ok(session.to_owned())
}

fn parse_video_project_id(args: &Value) -> Result<String, ToolError> {
    let raw = required(args, "projectId")?;
    let invalid = raw.len() > 128
        || raw == "."
        || raw == ".."
        || raw.contains("..")
        || raw.bytes().any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#'));
    if invalid {
        return Err(ToolError::new(
            "invalid_request",
            "projectId 不合法：必须为 1-128 字符的标识符，且不能包含路径分隔符",
        ));
    }
    Ok(raw.to_owned())
}

fn optional_u32_arg(args: &Value, key: &str) -> Result<Option<u32>, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed = value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ToolError::new("invalid_request", format!("{key} 必须是正整数")))?;
    Ok(Some(parsed))
}

fn optional_u64_arg(args: &Value, key: &str) -> Result<Option<u64>, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let parsed = value
        .as_u64()
        .ok_or_else(|| ToolError::new("invalid_request", format!("{key} 必须是非负整数")))?;
    Ok(Some(parsed))
}

fn optional_f32_arg(args: &Value, key: &str) -> Result<Option<f32>, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let num = value
        .as_f64()
        .ok_or_else(|| ToolError::new("invalid_request", format!("{key} 必须是数字")))?;
    if !num.is_finite() {
        return Err(ToolError::new("invalid_request", format!("{key} 必须是有限数字")));
    }
    Ok(Some(num as f32))
}

fn optional_bool_arg(args: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let b = value
        .as_bool()
        .ok_or_else(|| ToolError::new("invalid_request", format!("{key} 必须是布尔值")))?;
    Ok(Some(b))
}

struct ToolOutput {
    data: Value,
    images: Vec<Value>,
    is_error: bool,
}

impl ToolOutput {
    fn data(data: Value) -> Self {
        Self { data, images: Vec::new(), is_error: false }
    }
}

fn envelope_data<T: Serialize>(result: Result<Json<SuccessEnvelope<T>>, HttpApiError>) -> Result<Value, ToolError> {
    let Json(envelope) = result?;
    serde_json::to_value(envelope.data).map_err(|error| ToolError::new("internal_error", error.to_string()))
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    str_arg(args, key).ok_or_else(|| ToolError::new("invalid_request", format!("缺少参数 {key}")))
}

fn uuid_arg(args: &Value, key: &str) -> Result<Uuid, ToolError> {
    Uuid::parse_str(required(args, key)?).map_err(|_| ToolError::new("invalid_request", format!("{key} 必须是 UUID")))
}

/// 标准 base64（带填充）。studio-server 没有 base64 依赖，离线构建又不能加 crate —— 自己写十几行。
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

fn sniff_reference(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

async fn previews(state: &AppState, items: &[(Uuid, Uuid)], max: usize) -> (Vec<Value>, Vec<Value>) {
    let mut images = Vec::new();
    let mut warnings = Vec::new();
    for &(job_id, asset_id) in items.iter() {
        if images.len() >= max {
            break;
        }
        let Ok(permit) = state.thumbnail_slots.clone().acquire_owned().await else { break };
        let core = state.core.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            core.image_thumbnail_sized(job_id, asset_id, PREVIEW_EDGE)
        })
        .await;
        match result {
            Ok(Ok(Some(thumbnail))) => images.push(json!({
                "type": "image",
                "data": base64(&thumbnail.bytes),
                "mimeType": thumbnail.media_type,
            })),
            Ok(Ok(None)) => {}
            Ok(Err(error)) => warnings.push(json!({"assetId": asset_id, "message": error.to_string()})),
            Err(_) => warnings.push(json!({"assetId": asset_id, "message": "缩略图任务异常结束"})),
        }
    }
    (images, warnings)
}

async fn wait_job(state: &AppState, mut receipt: JobReceipt, args: &Value, default_wait: bool) -> JobReceipt {
    let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(default_wait);
    if !wait {
        return receipt;
    }
    let seconds = args.get("waitSeconds").and_then(Value::as_u64).unwrap_or(170).clamp(1, 600);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut transient_errors = 0u8;
    while matches!(receipt.state, JobState::Queued | JobState::Running) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        match state.core.get_job(receipt.job_id) {
            Ok(Some(next)) => {
                transient_errors = 0;
                receipt = next;
            }
            Ok(None) => {
                if let Some(video) = &state.video {
                    match video_routes::video_job_receipt(&video.video, receipt.job_id) {
                        Ok(Some(next)) => {
                            transient_errors = 0;
                            receipt = next;
                            continue;
                        }
                        Ok(None) => break,
                        Err(_) if transient_errors < 2 => {
                            transient_errors += 1;
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                break;
            }
            Err(_) if transient_errors < 2 => {
                transient_errors += 1;
            }
            Err(_) => break,
        }
    }
    receipt
}

async fn receipt_output(state: &AppState, receipt: JobReceipt, want_preview: bool) -> Result<ToolOutput, ToolError> {
    let mut data = serde_json::to_value(&receipt).map_err(|error| ToolError::new("internal_error", error.to_string()))?;
    let mut images = Vec::new();
    if receipt.state == JobState::Succeeded && want_preview {
        let items: Vec<(Uuid, Uuid)> = receipt
            .artifacts
            .iter()
            .filter_map(|artifact| Uuid::parse_str(&artifact.asset_id).ok().map(|asset| (receipt.job_id, asset)))
            .collect();
        let (blocks, warnings) = previews(state, &items, MAX_PREVIEWS).await;
        images = blocks;
        if !warnings.is_empty() {
            data["previewWarnings"] = Value::Array(warnings);
        }
    }
    if matches!(receipt.state, JobState::Queued | JobState::Running) {
        data["hint"] = json!("任务还在进行，稍后用 studio_job_status 查询 jobId。");
    }
    let is_error = matches!(receipt.state, JobState::Failed | JobState::Cancelled);
    Ok(ToolOutput { data, images, is_error })
}

async fn call_tool(state: &AppState, name: &str, args: &Value) -> Result<ToolOutput, ToolError> {
    let headers = HeaderMap::new();
    match name {
        "studio_status" => {
            let Json(health) = health(State(state.clone()), headers.clone()).await;
            let capabilities = envelope_data(capabilities(State(state.clone()), headers.clone()).await)
                .unwrap_or_else(|error| json!({"error": {"code": error.code, "message": error.message}}));
            let Json(comfyui) = agent_comfyui_status(State(state.clone())).await;
            Ok(ToolOutput::data(json!({
                "transport": "http",
                "health": health.data,
                "capabilities": capabilities,
                "comfyui": comfyui.data,
            })))
        }
        "studio_describe" => {
            let profiles = envelope_data(profiles(State(state.clone()), headers.clone()).await)?;
            let studio = envelope_data(studio_description(State(state.clone()), headers).await)?;
            let empty = profiles.get("profiles").and_then(Value::as_array).is_none_or(Vec::is_empty);
            let mut data = json!({"profiles": profiles.get("profiles").cloned().unwrap_or(json!([])), "studio": studio});
            if empty {
                data["hint"] = json!("Core 里还没有渠道。请在桌面端「渠道设置」新建渠道并保存密钥（Agent 通道刻意不能写渠道和密钥）。");
            }
            Ok(ToolOutput::data(data))
        }
        "studio_generate_image" => {
            let mut body = json!({
                "profileId": required(args, "profileId")?,
                "prompt": required(args, "prompt")?,
                "size": required(args, "size")?,
            });
            for (from, to) in [
                ("model", "model"),
                ("quality", "quality"),
                ("count", "count"),
                ("extraBody", "extraBody"),
                ("output_format", "outputFormat"),
                ("frame_count", "frameCount"),
                ("frame_duration_ms", "frameDurationMs"),
            ] {
                if let Some(value) = args.get(from).filter(|value| !value.is_null() && value.as_str() != Some("")) {
                    body[to] = value.clone();
                }
            }
            let input: ImageGenerateRequest = serde_json::from_value(body)
                .map_err(|error| ToolError::new("invalid_request", format!("参数不合法：{error}")))?;
            let (_, Json(envelope)) = generate_image(State(state.clone()), headers, Json(input)).await?;
            let receipt = wait_job(state, envelope.data, args, true).await;
            receipt_output(state, receipt, true).await
        }
        "studio_edit_image" => {
            if args.get("paths").and_then(Value::as_array).is_some_and(|paths| !paths.is_empty()) {
                return Err(ToolError::new(
                    "invalid_request",
                    "HTTP 腿不读本机路径（那会让任意 HTTP 请求读到本机文件）。参考图请用图库作品 assets，或改走 stdio 腿。",
                ));
            }
            let refs = args.get("assets").and_then(Value::as_array).cloned().unwrap_or_default();
            if refs.is_empty() {
                return Err(ToolError::new("invalid_request", "至少给一张参考图：assets（图库作品 {jobId, assetId}）。"));
            }
            if refs.len() > 8 {
                return Err(ToolError::new("invalid_request", "参考图最多 8 张"));
            }
            let mut images = Vec::new();
            let mut total = 0usize;
            for (index, item) in refs.iter().enumerate() {
                let job_id = uuid_arg(item, "jobId")?;
                let asset_id = uuid_arg(item, "assetId")?;
                let located = state.core.image_asset_path(job_id, asset_id).map_err(|error| ToolError::from(map_core_error(error, Uuid::new_v4())))?;
                let Some((path, _)) = located else {
                    return Err(ToolError::new("job_not_found", format!("图库里没有作品 {asset_id}")));
                };
                let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
                    .await
                    .map_err(|_| ToolError::new("internal_error", "读取作品异常结束"))?
                    .map_err(|error| ToolError::new("internal_error", format!("读取作品失败：{error}")))?;
                let media_type = sniff_reference(&bytes)
                    .ok_or_else(|| ToolError::new("invalid_request", format!("作品 {asset_id} 不是 PNG / JPEG / WebP，不能当参考图")))?;
                total += bytes.len();
                if bytes.len() > MAX_REFERENCE_BYTES || total > MAX_REFERENCE_TOTAL {
                    return Err(ToolError::new("invalid_request", "参考图超过 16 MiB / 合计 48 MiB 上限"));
                }
                let extension = media_type.rsplit('/').next().unwrap_or("png").replace("jpeg", "jpg");
                images.push(ImageInput { filename: format!("reference-{}.{extension}", index + 1), media_type: media_type.to_owned(), bytes });
            }
            let output_format = match str_arg(args, "output_format") {
                Some(format) => Some(
                    serde_json::from_value(json!(format))
                        .map_err(|_| ToolError::new("invalid_request", "output_format 只能是 png / jpeg / webp"))?,
                ),
                None => None,
            };
            if output_format == Some(studio_api::OutputFormat::Gif) {
                return Err(ToolError::new("unsupported_capability", "GIF 只能生成，不能作为编辑输出"));
            }
            let id = Uuid::new_v4();
            let metadata = ImageEditMetadata {
                profile_id: required(args, "profileId")?.to_owned(),
                model: str_arg(args, "model").map(str::to_owned),
                prompt: required(args, "prompt")?.to_owned(),
                size: str_arg(args, "size").map(str::to_owned),
                quality: str_arg(args, "quality").map(str::to_owned),
                output_format,
                extra_body: None,
                request_id: Some(id),
            };
            let request = ImageEditRequest { metadata, images };
            let (receipt, created) = state
                .core
                .enqueue_image_edit_job(id, &request)
                .map_err(|error| ToolError::from(map_core_error(error, id)))?;
            schedule_image_job(state, &receipt, created);
            let receipt = wait_job(state, receipt, args, true).await;
            receipt_output(state, receipt, true).await
        }
        "studio_job_status" => {
            let job_id = uuid_arg(args, "jobId")?;
            let Json(envelope) = job_status(State(state.clone()), headers, Path(job_id)).await?;
            let receipt = wait_job(state, envelope.data, args, false).await;
            let preview = args.get("preview").and_then(Value::as_bool).unwrap_or(true);
            receipt_output(state, receipt, preview).await
        }
        "studio_gallery" => {
            let mut query = HashMap::new();
            query.insert("limit".to_owned(), args.get("limit").and_then(Value::as_u64).unwrap_or(8).clamp(1, 48).to_string());
            for key in ["query", "media", "model", "cursor"] {
                if let Some(value) = str_arg(args, key) {
                    query.insert(key.to_owned(), value.to_owned());
                }
            }
            if let Some(favorite) = args.get("favorite").and_then(Value::as_bool) {
                query.insert("favorite".to_owned(), if favorite { "yes" } else { "no" }.to_owned());
            }
            let mut data = envelope_data(gallery_page(State(state.clone()), headers, Query(query)).await)?;
            let items: Vec<(Uuid, Uuid)> = data
                .get("items")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.get("mediaType").and_then(Value::as_str).is_some_and(|media| media.starts_with("image/")))
                        .filter_map(|item| {
                            let job = Uuid::parse_str(item.get("jobId")?.as_str()?).ok()?;
                            let asset = Uuid::parse_str(item.get("assetId")?.as_str()?).ok()?;
                            Some((job, asset))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let max = args.get("preview").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(MAX_PREVIEWS).min(MAX_PREVIEWS);
            let (images, warnings) = previews(state, &items, max).await;
            if !warnings.is_empty() {
                data["previewWarnings"] = Value::Array(warnings);
            }
            Ok(ToolOutput { data, images, is_error: false })
        }
        "studio_save_to_workspace" => {
            let job = required(args, "jobId")?.to_owned();
            let asset = required(args, "assetId")?.to_owned();
            Ok(ToolOutput::data(envelope_data(save_asset_workspace(State(state.clone()), headers, Path((job, asset))).await)?))
        }
        "studio_inspiration" => {
            let query = InspirationSearchQuery {
                q: str_arg(args, "q").map(str::to_owned),
                source: None,
                category: str_arg(args, "category").map(str::to_owned),
                limit: Some(args.get("limit").and_then(Value::as_u64).unwrap_or(10).clamp(1, 50) as usize),
            };
            Ok(ToolOutput::data(envelope_data(inspiration_search(State(state.clone()), headers, Query(query)).await)?))
        }
        "studio_generate_video" => {
            let video = state
                .video
                .as_ref()
                .ok_or_else(|| ToolError::new("unsupported_capability", "视频服务未初始化"))?;
            let profile_id = match str_arg(args, "profileId") {
                Some(id) => id.to_owned(),
                None => {
                    let list = state
                        .core
                        .profiles()
                        .map_err(|error| ToolError::from(map_core_error(error, Uuid::new_v4())))?;
                    list.iter()
                        .find(|p| p.credential_configured)
                        .or_else(|| list.first())
                        .map(|p| p.id.clone())
                        .ok_or_else(|| ToolError::new("profile_not_found", "尚未配置任何可用渠道，请先在桌面端「渠道设置」新建渠道。"))?
                }
            };
            let mut body = json!({
                "profileId": profile_id,
                "prompt": required(args, "prompt")?,
            });
            for key in [
                "model", "negativePrompt", "durationSeconds", "aspectRatio", "resolution",
                "fps", "firstFrameJobId", "firstFrameAssetId", "lastFrameJobId",
                "lastFrameAssetId", "generateAudio", "seed", "protocol", "extraBody",
                "attachToProjectId",
            ] {
                if let Some(v) = args.get(key).filter(|v| !v.is_null() && v.as_str() != Some("")) {
                    body[key] = v.clone();
                }
            }
            let input: studio_api::VideoGenerateRequest = serde_json::from_value(body)
                .map_err(|error| ToolError::new("invalid_request", format!("视频生成参数不合法：{error}")))?;
            let id = Uuid::new_v4();
            let (receipt, _) = video_routes::enqueue_and_spawn_video_generate(video, &input, id)
                .map_err(ToolError::from)?;
            let mut wait_args = args.clone();
            if wait_args.get("waitSeconds").is_none() {
                wait_args["waitSeconds"] = json!(300);
            }
            let receipt = wait_job(state, receipt, &wait_args, true).await;
            receipt_output(state, receipt, false).await
        }
        "studio_render_html_animation" => {
            let action = str_arg(args, "action").unwrap_or("render");
            if action == "list_templates" {
                let templates = studio_core::html_anim_service::builtin_templates();
                return Ok(ToolOutput::data(json!({ "templates": templates })));
            }
            let video = state
                .video
                .as_ref()
                .ok_or_else(|| ToolError::new("unsupported_capability", "视频服务未初始化"))?;
            let mut body = json!({});
            if let Some(tid) = str_arg(args, "templateId") {
                let tpl = studio_core::html_anim_service::find_template(tid)
                    .ok_or_else(|| ToolError::new("invalid_request", format!("未找到内置动画模板：{tid}")))?;
                body["title"] = json!(tpl.name);
                body["html"] = json!(tpl.html);
                body["width"] = json!(tpl.width);
                body["height"] = json!(tpl.height);
                body["fps"] = json!(tpl.fps);
                body["durationMs"] = json!(tpl.duration_ms);
            }
            for key in ["title", "html", "width", "height", "fps", "durationMs", "format", "transparent", "attachToProjectId"] {
                if let Some(v) = args.get(key).filter(|v| !v.is_null() && v.as_str() != Some("")) {
                    body[key] = v.clone();
                }
            }
            if body.get("html").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
                return Err(ToolError::new("invalid_request", "请提供 html 代码或内置 templateId"));
            }
            let input: studio_api::HtmlAnimationRenderRequest = serde_json::from_value(body)
                .map_err(|error| ToolError::new("invalid_request", format!("HTML 动画参数不合法：{error}")))?;
            let id = Uuid::new_v4();
            let (receipt, _) = video_routes::enqueue_and_spawn_html_anim(video, &input, id)
                .map_err(ToolError::from)?;
            let mut wait_args = args.clone();
            if wait_args.get("waitSeconds").is_none() {
                wait_args["waitSeconds"] = json!(180);
            }
            let receipt = wait_job(state, receipt, &wait_args, true).await;
            receipt_output(state, receipt, false).await
        }
        "studio_video_project" => {
            let video = state
                .video
                .as_ref()
                .ok_or_else(|| ToolError::new("unsupported_capability", "视频服务未初始化"))?;
            let action = required(args, "action")?;
            match action {
                "list" => {
                    let svc = video.video.clone();
                    let projects = tokio::task::spawn_blocking(move || svc.list_projects())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "视频工程列表任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "projects": projects })))
                }
                "create" => {
                    let name = str_arg(args, "name").unwrap_or("未命名视频工程").to_owned();
                    if name.chars().count() > 200 {
                        return Err(ToolError::new("invalid_request", "工程名称不能超过 200 字"));
                    }
                    let req_width = optional_u32_arg(args, "width")?;
                    let req_height = optional_u32_arg(args, "height")?;
                    let req_fps = optional_u32_arg(args, "fps")?;
                    let requested_spec = if req_width.is_some() || req_height.is_some() || req_fps.is_some() {
                        let defaults = studio_api::VideoCanvasSpec::default();
                        let spec = studio_api::VideoCanvasSpec {
                            width: req_width.unwrap_or(defaults.width),
                            height: req_height.unwrap_or(defaults.height),
                            fps: req_fps.unwrap_or(defaults.fps),
                        };
                        if let Err(msg) = video_routes::validate_canvas_spec(&spec) {
                            return Err(ToolError::new("invalid_request", msg));
                        }
                        Some(spec)
                    } else {
                        None
                    };
                    let svc = video.video.clone();
                    let project = tokio::task::spawn_blocking(move || {
                        let mut project = svc.create_project(&name)?;
                        if let Some(spec) = requested_spec {
                            project = svc.edit_project(&project.id, video_routes::VideoEdit::SetCanvasSpec { spec })?;
                        }
                        Ok::<_, video_routes::VideoServiceError>(project)
                    })
                    .await
                    .map_err(|_| ToolError::new("internal_error", "创建视频工程任务异常结束"))?
                    .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "get" => {
                    let pid = required(args, "projectId")?.to_owned();
                    let svc = video.video.clone();
                    let project = tokio::task::spawn_blocking(move || svc.get_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "读取视频工程任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "delete" => {
                    let pid = required(args, "projectId")?.to_owned();
                    let svc = video.video.clone();
                    let deleted = tokio::task::spawn_blocking(move || svc.delete_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "删除视频工程任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "deleted": deleted })))
                }
                "attach_gallery" => {
                    let pid = parse_video_project_id(args)?;
                    let attach = video_routes::AttachGalleryClipRequest {
                        job_id: required(args, "jobId")?.to_owned(),
                        asset_id: required(args, "assetId")?.to_owned(),
                        duration_ms: optional_u64_arg(args, "durationMs")?,
                        ken_burns: args.get("kenBurns").cloned().and_then(|v| serde_json::from_value(v).ok()),
                    };
                    let project = video_routes::attach_gallery_clip_inner(video, &pid, attach, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "attach_pip" => {
                    let pid = parse_video_project_id(args)?;
                    let pip_req = video_routes::AttachGalleryPipRequest {
                        job_id: required(args, "jobId")?.to_owned(),
                        asset_id: required(args, "assetId")?.to_owned(),
                        start_ms: optional_u64_arg(args, "startMs")?,
                        end_ms: optional_u64_arg(args, "endMs")?,
                        duration_ms: optional_u64_arg(args, "durationMs")?,
                        x: optional_f32_arg(args, "x")?,
                        y: optional_f32_arg(args, "y")?,
                        scale: optional_f32_arg(args, "scale")?,
                        opacity: optional_f32_arg(args, "opacity")?,
                        label: str_arg(args, "label").map(str::to_owned),
                    };
                    let project = video_routes::attach_gallery_pip_inner(video, &pid, pip_req, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "export_srt" => {
                    let pid = parse_video_project_id(args)?;
                    let svc = video.video.clone();
                    let pid_clone = pid.clone();
                    let project = tokio::task::spawn_blocking(move || svc.get_project(&pid_clone))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "导出字幕任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    let srt = studio_core::video_service::export_overlays_to_srt(&project.overlays);
                    Ok(ToolOutput::data(json!({
                        "projectId": pid,
                        "srt": srt,
                        "subtitleCount": project.overlays.len(),
                    })))
                }
                "tts_voiceover" => {
                    let pid = parse_video_project_id(args)?;
                    let provider_val = args
                        .get("provider")
                        .cloned()
                        .ok_or_else(|| ToolError::new("invalid_request", "缺少参数 provider"))?;
                    let provider: studio_core::tts_service::TtsProviderKind =
                        serde_json::from_value(provider_val).map_err(|_| {
                            ToolError::new(
                                "invalid_request",
                                "provider 必须是 eleven_labs_compat | open_ai_speech | windows_sapi",
                            )
                        })?;
                    let text = required(args, "text")?.to_owned();
                    let req = video_routes::TtsVoiceoverRequest {
                        provider,
                        text,
                        base_url: str_arg(args, "baseUrl").map(str::to_owned),
                        api_key: str_arg(args, "apiKey").map(str::to_owned),
                        voice_id: str_arg(args, "voiceId").map(str::to_owned),
                        voice_name: str_arg(args, "voiceName").map(str::to_owned),
                        model_id: str_arg(args, "modelId").map(str::to_owned),
                        speed: optional_f32_arg(args, "speed")?,
                        stability: optional_f32_arg(args, "stability")?,
                        similarity_boost: optional_f32_arg(args, "similarityBoost")?,
                        start_ms: optional_u64_arg(args, "startMs")?,
                        volume: optional_f32_arg(args, "volume")?,
                        attach_subtitles: optional_bool_arg(args, "attachSubtitles")?,
                        replace_subtitles: optional_bool_arg(args, "replaceSubtitles")?,
                        clip_name: str_arg(args, "clipName").map(str::to_owned),
                    };
                    let outcome = video_routes::tts_voiceover_inner(video, &pid, req, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(outcome).unwrap_or(Value::Null)))
                }
                "edit" => {
                    let pid = required(args, "projectId")?.to_owned();
                    let edit_val = args.get("edit").cloned()
                        .ok_or_else(|| ToolError::new("invalid_request", "缺少参数 edit"))?;
                    let edit: video_routes::VideoEdit = serde_json::from_value(edit_val)
                        .map_err(|e| ToolError::new("invalid_request", format!("edit 操作不合法：{e}")))?;
                    let svc = video.video.clone();
                    let project = tokio::task::spawn_blocking(move || svc.edit_project(&pid, edit))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "编辑视频工程任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "undo" => {
                    let pid = parse_video_project_id(args)?;
                    let svc = video.video.clone();
                    let project = tokio::task::spawn_blocking(move || svc.undo_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "撤销视频工程编辑任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "redo" => {
                    let pid = parse_video_project_id(args)?;
                    let svc = video.video.clone();
                    let project = tokio::task::spawn_blocking(move || svc.redo_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "重做视频工程编辑任务异常结束"))?
                        .map_err(map_video_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "export" => {
                    let pid = required(args, "projectId")?;
                    let format = str_arg(args, "format").unwrap_or("mp4");
                    let receipt = video_routes::enqueue_and_spawn_export(video, pid, format, Uuid::new_v4())
                        .map_err(ToolError::from)?;
                    let mut wait_args = args.clone();
                    if wait_args.get("waitSeconds").is_none() {
                        wait_args["waitSeconds"] = json!(300);
                    }
                    let receipt = wait_job(state, receipt, &wait_args, true).await;
                    receipt_output(state, receipt, false).await
                }
                other => Err(ToolError::new("invalid_request", format!("不支持的视频工程动作：{other}"))),
            }
        }
        "studio_canvas_design" => {
            let action = required(args, "action")?;
            let session = parse_canvas_session(args)?;
            match action {
                "digest" => Ok(ToolOutput::data(envelope_data(canvas_digest(State(state.clone()), headers, Path(session)).await)?)),
                "get" => Ok(ToolOutput::data(envelope_data(canvas_get_state(State(state.clone()), headers, Path(session)).await)?)),
                "push" => {
                    let mut raw = args.get("state").cloned()
                        .ok_or_else(|| ToolError::new("invalid_request", "push 动作需要提供 state 对象"))?;
                    if raw.get("updatedAt").is_none() {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        raw["updatedAt"] = json!(now_ms);
                    }
                    let bytes = Bytes::from(serde_json::to_vec(&raw).map_err(|e| ToolError::new("invalid_request", e.to_string()))?);
                    Ok(ToolOutput::data(envelope_data(canvas_push(State(state.clone()), headers, Path(session), bytes).await)?))
                }
                other => Err(ToolError::new("invalid_request", format!("不支持的画布动作：{other}"))),
            }
        }
        "studio_prompt_compile" => {
            let formats: Vec<String> = args
                .get("formats")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["moss".to_owned()]);
            let include_negative = args.get("includeNegative").and_then(Value::as_bool).unwrap_or(true);
            let draft = if let Some(d) = args.get("draft").filter(|v| v.is_object()) {
                d.clone()
            } else if let Some(text) = str_arg(args, "text") {
                let parsed = state
                    .core
                    .parse_prompt_text(studio_api::PromptTextRequest {
                        text: text.to_owned(),
                        show_nsfw: false,
                    })
                    .map_err(|e| ToolError::new("invalid_request", e.to_string()))?;
                serde_json::to_value(parsed).map_err(|e| ToolError::new("internal_error", e.to_string()))?
            } else {
                return Err(ToolError::new("invalid_request", "请至少提供 text 或 draft"));
            };
            let compiled = state
                .core
                .compile_prompt_draft(draft, &formats, include_negative)
                .map_err(|e| ToolError::new("invalid_request", e.to_string()))?;
            Ok(ToolOutput::data(serde_json::to_value(compiled).unwrap_or(Value::Null)))
        }
        "studio_midi_project" => {
            let action = required(args, "action")?;
            match action {
                "templates" => {
                    let midi = state.midi.clone();
                    let templates = tokio::task::spawn_blocking(move || midi.list_templates())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "MIDI 模板列表任务异常结束"))?;
                    Ok(ToolOutput::data(json!({ "templates": templates })))
                }
                "list" => {
                    let midi = state.midi.clone();
                    let projects = tokio::task::spawn_blocking(move || midi.list_projects())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "MIDI 工程列表任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "projects": projects })))
                }
                "create" => {
                    let mut body = serde_json::Map::new();
                    if let Some(raw_name) = args.get("name").filter(|v| !v.is_null()) {
                        let Some(name_str) = raw_name.as_str() else {
                            return Err(ToolError::new("invalid_request", "name 必须是字符串"));
                        };
                        let trimmed = name_str.trim();
                        if trimmed.chars().count() > 120 {
                            return Err(ToolError::new("invalid_request", "工程名称不能超过 120 字"));
                        }
                        if !trimmed.is_empty() {
                            body.insert("name".to_owned(), json!(trimmed));
                        }
                    }
                    if let Some(raw_bpm) = args.get("bpm").filter(|v| !v.is_null()) {
                        let Some(bpm) = raw_bpm.as_f64() else {
                            return Err(ToolError::new("invalid_request", "bpm 必须是数字"));
                        };
                        if !bpm.is_finite() || !(30.0..=300.0).contains(&bpm) {
                            return Err(ToolError::new("invalid_request", "bpm 必须在 30-300 之间"));
                        }
                        body.insert("bpm".to_owned(), raw_bpm.clone());
                    }
                    if let Some(raw_tpl) = args.get("templateId").filter(|v| !v.is_null()) {
                        let Some(tpl_str) = raw_tpl.as_str() else {
                            return Err(ToolError::new("invalid_request", "templateId 必须是字符串"));
                        };
                        let trimmed = tpl_str.trim();
                        if trimmed.is_empty() || trimmed.len() > 128 {
                            return Err(ToolError::new("invalid_request", "templateId 长度须在 1-128 之间"));
                        }
                        body.insert("templateId".to_owned(), json!(trimmed));
                    }
                    let req: midi_routes::MidiProjectCreateRequest =
                        serde_json::from_value(Value::Object(body)).map_err(|error| {
                            ToolError::new("invalid_request", format!("创建 MIDI 工程参数不合法：{error}"))
                        })?;
                    let midi = state.midi.clone();
                    let project = tokio::task::spawn_blocking(move || midi.create_project(req))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "创建 MIDI 工程任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "get" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let project = tokio::task::spawn_blocking(move || midi.get_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "读取 MIDI 工程任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "edit" => {
                    let pid = parse_midi_project_id(args)?;
                    let edit_val = args
                        .get("edit")
                        .cloned()
                        .ok_or_else(|| ToolError::new("invalid_request", "缺少参数 edit"))?;
                    let edit: midi_routes::MidiEdit = serde_json::from_value(edit_val)
                        .map_err(|e| ToolError::new("invalid_request", format!("edit 操作不合法：{e}")))?;
                    let midi = state.midi.clone();
                    let project = tokio::task::spawn_blocking(move || midi.edit_project(&pid, edit))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "编辑 MIDI 工程任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "undo" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let project = tokio::task::spawn_blocking(move || midi.undo_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "撤销 MIDI 工程编辑任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "redo" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let project = tokio::task::spawn_blocking(move || midi.redo_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "重做 MIDI 工程编辑任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "render_wav" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let rendered = tokio::task::spawn_blocking(move || midi.render_wav(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "合成 MIDI WAV 任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    let wav_bytes = rendered.wav_bytes.len();
                    let wav_base64 = midi_routes::base64_encode(&rendered.wav_bytes);
                    Ok(ToolOutput::data(json!({
                        "wavBase64": wav_base64,
                        "wavBytes": wav_bytes,
                        "sampleRate": rendered.sample_rate,
                        "channels": rendered.channels,
                        "durationMs": rendered.duration_ms,
                        "beatMarkersMs": rendered.beat_markers_ms,
                    })))
                }
                "send_to_video" => {
                    let pid = parse_midi_project_id(args)?;
                    let video_project_id = midi_routes::validate_identifier(
                        required(args, "videoProjectId")?,
                        "videoProjectId",
                    )
                    .map_err(|message| ToolError::new("invalid_request", message))?;
                    let start_ms = match args.get("startMs") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(
                            v.as_u64()
                                .ok_or_else(|| ToolError::new("invalid_request", "startMs 必须是非负整数"))?,
                        ),
                    };
                    let volume = match args.get("volume") {
                        None | Some(Value::Null) => None,
                        Some(v) => {
                            let num = v
                                .as_f64()
                                .ok_or_else(|| ToolError::new("invalid_request", "volume 必须是数字"))?;
                            if !num.is_finite() || !(0.0..=2.0).contains(&num) {
                                return Err(ToolError::new("invalid_request", "volume 必须在 0.0-2.0 之间"));
                            }
                            Some(num as f32)
                        }
                    };
                    let outcome = midi_routes::send_to_video_inner(
                        state.midi.clone(),
                        state.video.as_ref().map(|v| v.video.clone()),
                        pid,
                        midi_routes::SendToVideoRequest {
                            video_project_id,
                            start_ms,
                            volume,
                        },
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(outcome).unwrap_or(Value::Null)))
                }
                "export_mid" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let bytes = tokio::task::spawn_blocking(move || midi.export_smf(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "导出 SMF MIDI 任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(json!({
                        "midBase64": midi_routes::base64_encode(&bytes),
                        "bytes": bytes.len(),
                        "mediaType": "audio/midi",
                    })))
                }
                "import_mid" => {
                    let mid_base64 = required(args, "midBase64")?.to_owned();
                    let name = match args.get("name") {
                        None | Some(Value::Null) => None,
                        Some(v) => {
                            let Some(s) = v.as_str() else {
                                return Err(ToolError::new("invalid_request", "name 必须是字符串"));
                            };
                            if s.trim().chars().count() > 120 {
                                return Err(ToolError::new("invalid_request", "工程名称不能超过 120 字"));
                            }
                            Some(s.trim().to_owned()).filter(|s| !s.is_empty())
                        }
                    };
                    let project = midi_routes::import_mid_inner(
                        state.midi.clone(),
                        midi_routes::ImportMidRequest { name, mid_base64 },
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "delete" => {
                    let pid = parse_midi_project_id(args)?;
                    let midi = state.midi.clone();
                    let deleted = tokio::task::spawn_blocking(move || midi.delete_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "删除 MIDI 工程任务异常结束"))?
                        .map_err(map_midi_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "deleted": deleted })))
                }
                other => Err(ToolError::new("invalid_request", format!("不支持的 MIDI 工程动作：{other}"))),
            }
        }
        "studio_storyboard" => {
            let action = required(args, "action")?;
            match action {
                "list" => {
                    let sb = state.storyboard.clone();
                    let storyboards = tokio::task::spawn_blocking(move || sb.list_projects())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "分镜工程列表任务异常结束"))?
                        .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "storyboards": storyboards })))
                }
                "create" => {
                    let title = required(args, "title")?.to_owned();
                    let script = required(args, "script")?.to_owned();
                    let req = studio_core::storyboard_service::StoryboardCreateRequest {
                        title,
                        script,
                        style_preset: str_arg(args, "stylePreset").map(str::to_owned),
                        width: optional_u32_arg(args, "width")?,
                        height: optional_u32_arg(args, "height")?,
                        fps: optional_u32_arg(args, "fps")?,
                        bgm_template_id: str_arg(args, "bgmTemplateId").map(str::to_owned),
                        target_shots: optional_u32_arg(args, "targetShots")?.map(|n| n as usize),
                    };
                    let sb = state.storyboard.clone();
                    let project = tokio::task::spawn_blocking(move || sb.create_from_script(req))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "创建分镜工程任务异常结束"))?
                        .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "get" => {
                    let pid = parse_storyboard_id(args, "projectId")?;
                    let sb = state.storyboard.clone();
                    let project = tokio::task::spawn_blocking(move || sb.get_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "读取分镜工程任务异常结束"))?
                        .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "update" => {
                    let pid = parse_storyboard_id(args, "projectId")?;
                    let shots = match args.get("shots") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(
                            serde_json::from_value(v.clone()).map_err(|err| {
                                ToolError::new("invalid_request", format!("shots 格式不合法：{err}"))
                            })?,
                        ),
                    };
                    let req = studio_core::storyboard_service::StoryboardUpdateRequest {
                        title: str_arg(args, "title").map(str::to_owned),
                        script: str_arg(args, "script").map(str::to_owned),
                        style_preset: str_arg(args, "stylePreset").map(str::to_owned),
                        bgm_template_id: args
                            .get("bgmTemplateId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        shots,
                    };
                    let sb = state.storyboard.clone();
                    let project =
                        tokio::task::spawn_blocking(move || sb.update_project(&pid, req))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "更新分镜工程任务异常结束")
                            })?
                            .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "bind_shot" => {
                    let pid = parse_storyboard_id(args, "projectId")?;
                    let shot_id = parse_storyboard_id(args, "shotId")?;
                    let job_id = uuid_arg(args, "jobId")?.to_string();
                    let asset_id = uuid_arg(args, "assetId")?.to_string();
                    let sb = state.storyboard.clone();
                    let project = tokio::task::spawn_blocking(move || {
                        sb.bind_shot_asset(&pid, &shot_id, job_id, asset_id)
                    })
                    .await
                    .map_err(|_| ToolError::new("internal_error", "分镜绑定素材任务异常结束"))?
                    .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
                }
                "assemble" => {
                    let pid = parse_storyboard_id(args, "projectId")?;
                    let outcome = storyboard_routes::assemble_inner(
                        state.core.clone(),
                        state.storyboard.clone(),
                        state.video.as_ref().map(|v| v.video.clone()),
                        state.midi.clone(),
                        pid,
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(outcome).unwrap_or(Value::Null)))
                }
                "delete" => {
                    let pid = parse_storyboard_id(args, "projectId")?;
                    let sb = state.storyboard.clone();
                    let deleted = tokio::task::spawn_blocking(move || sb.delete_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "删除分镜工程任务异常结束"))?
                        .map_err(map_storyboard_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "deleted": deleted })))
                }
                other => Err(ToolError::new(
                    "invalid_request",
                    format!("不支持的分镜工程动作：{other}"),
                )),
            }
        }
        "studio_rig_project" => {
            let action = required(args, "action")?;
            match action {
                "list" => {
                    let rig = state.rig.clone();
                    let projects = tokio::task::spawn_blocking(move || rig.list_projects())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "SoulRig 工程列表任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "projects": projects })))
                }
                "get" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let rig = state.rig.clone();
                    let project = tokio::task::spawn_blocking(move || rig.get_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "读取 SoulRig 工程任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "create_demo" => {
                    let req = rig_routes::CreateDemoRequest {
                        name: str_arg(args, "name").map(str::to_owned),
                        preset_id: str_arg(args, "presetId").map(str::to_owned),
                    };
                    let project = rig_routes::create_demo_inner(state.rig.clone(), req, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "import_psd" => {
                    if args.get("psdPath").is_some_and(|v| !v.is_null()) {
                        return Err(ToolError::new(
                            "invalid_request",
                            "HTTP 通道不读取本机路径，请传 psdBase64 或使用 stdio 腿",
                        ));
                    }
                    let psd_base64 = required(args, "psdBase64")?.to_owned();
                    let req = rig_routes::ImportPsdRequest {
                        name: str_arg(args, "name").map(str::to_owned),
                        psd_base64,
                        preset_id: str_arg(args, "presetId").map(str::to_owned),
                    };
                    let project = rig_routes::import_psd_inner(state.rig.clone(), req, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "decompose_image" => {
                    if args.get("imagePath").is_some_and(|v| !v.is_null()) {
                        return Err(ToolError::new(
                            "invalid_request",
                            "HTTP 通道不读取本机路径，请传 imageBase64 或作品图库 { jobId, assetId }，或使用 stdio 腿",
                        ));
                    }
                    let req = rig_routes::DecomposeImageRequest {
                        name: str_arg(args, "name").map(str::to_owned),
                        image_base64: str_arg(args, "imageBase64").map(str::to_owned),
                        job_id: str_arg(args, "jobId").map(str::to_owned),
                        asset_id: str_arg(args, "assetId").map(str::to_owned),
                        mode: str_arg(args, "mode").map(str::to_owned),
                        profile_id: str_arg(args, "profileId").map(str::to_owned),
                        model: str_arg(args, "model").map(str::to_owned),
                        target_max_dim: optional_u32_arg(args, "targetMaxDim")?,
                        preset_id: str_arg(args, "presetId").map(str::to_owned),
                        decomposer_plugin_id: str_arg(args, "decomposerPluginId").map(str::to_owned),
                    };
                    let outcome = rig_routes::decompose_image_inner(
                        state.rig.clone(),
                        state.core.clone(),
                        req,
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(outcome).unwrap_or(Value::Null),
                    ))
                }
                "auto_rig" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let overrides = match args.get("overrides") {
                        None | Some(Value::Null) => HashMap::new(),
                        Some(v) => serde_json::from_value(v.clone()).map_err(|err| {
                            ToolError::new("invalid_request", format!("overrides 格式不合法：{err}"))
                        })?,
                    };
                    let req = rig_routes::AutoRigRequest {
                        preset_id: str_arg(args, "presetId").map(str::to_owned),
                        overrides,
                    };
                    let project =
                        rig_routes::auto_rig_inner(state.rig.clone(), pid, req, Uuid::new_v4())
                            .await
                            .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "update_layer" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let lid = parse_rig_id(args, "layerId")?;
                    let draw_order = match args.get("drawOrder") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(
                            v.as_i64()
                                .and_then(|n| i32::try_from(n).ok())
                                .ok_or_else(|| ToolError::new("invalid_request", "drawOrder 必须是整数"))?,
                        ),
                    };
                    let mask_meshes = match args.get("maskMeshes") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(
                            serde_json::from_value::<Vec<String>>(v.clone()).map_err(|err| {
                                ToolError::new("invalid_request", format!("maskMeshes 必须是字符串数组：{err}"))
                            })?,
                        ),
                    };
                    let req = rig_routes::UpdateLayerRequest {
                        semantic: str_arg(args, "semantic").map(str::to_owned),
                        side: str_arg(args, "side").map(str::to_owned),
                        visible: optional_bool_arg(args, "visible")?,
                        opacity: optional_f32_arg(args, "opacity")?,
                        draw_order,
                        mask_meshes,
                        invert_mask: optional_bool_arg(args, "invertMask")?,
                    };
                    let rig = state.rig.clone();
                    let project =
                        tokio::task::spawn_blocking(move || rig.update_layer(&pid, &lid, req))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "更新 SoulRig 图层任务异常结束")
                            })?
                            .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "update_params" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let values_val = args
                        .get("values")
                        .cloned()
                        .ok_or_else(|| ToolError::new("invalid_request", "缺少参数 values"))?;
                    let values: HashMap<String, f32> = serde_json::from_value(values_val)
                        .map_err(|err| {
                            ToolError::new("invalid_request", format!("values 必须是参数名到数字的映射：{err}"))
                        })?;
                    let req = rig_routes::UpdateParametersRequest { values };
                    let rig = state.rig.clone();
                    let project =
                        tokio::task::spawn_blocking(move || rig.update_parameters(&pid, req))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "更新 SoulRig 参数任务异常结束")
                            })?
                            .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "update_physics" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let wind = match args.get("wind") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|err| {
                            ToolError::new("invalid_request", format!("wind 参数不合法：{err}"))
                        })?),
                    };
                    let gravity = match args.get("gravity") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|err| {
                            ToolError::new("invalid_request", format!("gravity 参数不合法：{err}"))
                        })?),
                    };
                    let req = rig_routes::UpdatePhysicsRequest {
                        group_id: str_arg(args, "groupId").map(str::to_owned),
                        stiffness: optional_f32_arg(args, "stiffness")?,
                        damping: optional_f32_arg(args, "damping")?,
                        wind,
                        gravity,
                    };
                    let rig = state.rig.clone();
                    let project =
                        tokio::task::spawn_blocking(move || rig.update_physics(&pid, req))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "更新 SoulRig 物理参数任务异常结束")
                            })?
                            .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(json!({ "project": project })))
                }
                "export_soulrig" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let rig = state.rig.clone();
                    let outcome =
                        tokio::task::spawn_blocking(move || rig.export_soulrig_to_disk(&pid))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "导出 .soulrig 任务异常结束")
                            })?
                            .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(outcome).unwrap_or(Value::Null),
                    ))
                }
                "export_psd" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let rig = state.rig.clone();
                    let outcome = tokio::task::spawn_blocking(move || rig.export_psd_to_disk(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "导出 PSD 任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(outcome).unwrap_or(Value::Null),
                    ))
                }
                "export_gif" => {
                    const MAX_INLINE_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
                    let pid = parse_rig_id(args, "projectId")?;
                    let save_to_gallery = optional_bool_arg(args, "saveToGallery")?;
                    let req = rig_routes::ExportGifRequest {
                        motion: str_arg(args, "motion").map(str::to_owned),
                        width: optional_u32_arg(args, "width")?,
                        height: optional_u32_arg(args, "height")?,
                        fps: optional_u32_arg(args, "fps")?,
                        frames: optional_u32_arg(args, "frames")?.map(|n| n as usize),
                        save_to_gallery,
                    };
                    let (outcome, _gif_bytes) = rig_routes::export_gif_inner(
                        state.rig.clone(),
                        state.core.clone(),
                        pid,
                        req,
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    let mut data = serde_json::to_value(&outcome).unwrap_or(Value::Null);
                    let mut images = Vec::new();
                    if let (Some(jid), Some(aid)) = (&outcome.job_id, &outcome.asset_id) {
                        if let (Ok(job_uuid), Ok(asset_uuid)) =
                            (Uuid::parse_str(jid), Uuid::parse_str(aid))
                        {
                            let (blocks, warnings) =
                                previews(state, &[(job_uuid, asset_uuid)], 1).await;
                            // 与 stdio 腿完全对称：仅在图库预览图 <= 2 MiB 时附带内联 image block
                            let under_limit = blocks.iter().all(|b| {
                                b.get("data")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| (s.len() * 3) / 4 <= MAX_INLINE_PREVIEW_BYTES)
                            });
                            if under_limit {
                                images = blocks;
                            } else {
                                data["previewOmitted"] = json!(true);
                            }
                            if !warnings.is_empty() {
                                data["previewWarnings"] = Value::Array(warnings);
                            }
                        }
                    } else if save_to_gallery == Some(false) {
                        data["previewNote"] = json!(
                            "saveToGallery=false，未收录作品图库，预览动画已保存至 savedPath；如需内联预览图请设 saveToGallery=true"
                        );
                    }
                    Ok(ToolOutput {
                        data,
                        images,
                        is_error: false,
                    })
                }
                "list_motions" => {
                    let resp = state.rig.list_motions();
                    Ok(ToolOutput::data(
                        serde_json::to_value(resp).unwrap_or(Value::Null),
                    ))
                }
                "render_motion_gif" => {
                    const MAX_INLINE_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
                    let pid = parse_rig_id(args, "projectId")?;
                    let save_to_gallery = optional_bool_arg(args, "saveToGallery")?;
                    let motion_ids = match args.get("motionIds") {
                        None | Some(Value::Null) => None,
                        Some(v) => Some(
                            serde_json::from_value::<Vec<String>>(v.clone()).map_err(|err| {
                                ToolError::new(
                                    "invalid_request",
                                    format!("motionIds 必须是字符串数组：{err}"),
                                )
                            })?,
                        ),
                    };
                    let req = rig_routes::RenderMotionGifRequest {
                        motion_id: str_arg(args, "motionId").map(str::to_owned),
                        motion: None,
                        motion_ids,
                        width: optional_u32_arg(args, "width")?,
                        height: optional_u32_arg(args, "height")?,
                        fps: optional_u32_arg(args, "fps")?,
                        save_to_gallery: Some(save_to_gallery.unwrap_or(true)),
                        include_base64: Some(false),
                        max_bytes: None,
                        ambient_preset: str_arg(args, "ambientPreset").map(str::to_owned),
                    };
                    let (outcome, _gif_bytes) = rig_routes::render_motion_gif_inner(
                        state.rig.clone(),
                        state.core.clone(),
                        pid,
                        req,
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    let mut data = serde_json::to_value(&outcome).unwrap_or(Value::Null);
                    let mut images = Vec::new();
                    if let (Some(jid), Some(aid)) = (&outcome.job_id, &outcome.asset_id) {
                        if let (Ok(job_uuid), Ok(asset_uuid)) =
                            (Uuid::parse_str(jid), Uuid::parse_str(aid))
                        {
                            let (blocks, warnings) =
                                previews(state, &[(job_uuid, asset_uuid)], 1).await;
                            let under_limit = blocks.iter().all(|b| {
                                b.get("data")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| (s.len() * 3) / 4 <= MAX_INLINE_PREVIEW_BYTES)
                            });
                            if under_limit {
                                images = blocks;
                            } else {
                                data["previewOmitted"] = json!(true);
                            }
                            if !warnings.is_empty() {
                                data["previewWarnings"] = Value::Array(warnings);
                            }
                        }
                    } else if save_to_gallery == Some(false) {
                        data["previewNote"] = json!(
                            "saveToGallery=false，未收录作品图库，3D 动作动画已保存至 savedPath；如需内联预览图请设 saveToGallery=true"
                        );
                    }
                    Ok(ToolOutput {
                        data,
                        images,
                        is_error: false,
                    })
                }
                "push_to_video" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let req = rig_routes::PushToVideoRequest {
                        video_project_id: str_arg(args, "videoProjectId").map(str::to_owned),
                        motion: str_arg(args, "motion").map(str::to_owned),
                        width: optional_u32_arg(args, "width")?,
                        height: optional_u32_arg(args, "height")?,
                        fps: optional_u32_arg(args, "fps")?,
                        frames: optional_u32_arg(args, "frames")?.map(|n| n as usize),
                    };
                    let outcome = rig_routes::push_to_video_inner(
                        state.rig.clone(),
                        state.core.clone(),
                        state.video.as_ref().map(|v| v.video.clone()),
                        pid,
                        req,
                        Uuid::new_v4(),
                    )
                    .await
                    .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(outcome).unwrap_or(Value::Null),
                    ))
                }
                "list_plugins" => {
                    let rig = state.rig.clone();
                    let resp = tokio::task::spawn_blocking(move || rig.list_plugins())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "查询插件列表任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(resp).unwrap_or(Value::Null),
                    ))
                }
                "reload_plugins" => {
                    let rig = state.rig.clone();
                    let resp = tokio::task::spawn_blocking(move || rig.reload_plugins())
                        .await
                        .map_err(|_| ToolError::new("internal_error", "热重载插件任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(resp).unwrap_or(Value::Null),
                    ))
                }
                "toggle_plugin" => {
                    let plugin_id = parse_rig_id(args, "pluginId")?;
                    let enabled = optional_bool_arg(args, "enabled")?.ok_or_else(|| {
                        ToolError::new("invalid_request", "缺少布尔参数 enabled")
                    })?;
                    let rig = state.rig.clone();
                    let resp =
                        tokio::task::spawn_blocking(move || rig.toggle_plugin(&plugin_id, enabled))
                            .await
                            .map_err(|_| {
                                ToolError::new("internal_error", "切换插件启停任务异常结束")
                            })?
                            .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(resp).unwrap_or(Value::Null),
                    ))
                }
                "run_exporter_plugin" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let plugin_id = parse_rig_id(args, "pluginId")?;
                    let req = rig_routes::RunExporterPluginRequest {
                        file_name: str_arg(args, "fileName").map(str::to_owned),
                    };
                    let rig = state.rig.clone();
                    let resp = tokio::task::spawn_blocking(move || {
                        rig.run_exporter_plugin(&pid, &plugin_id, req)
                    })
                    .await
                    .map_err(|_| ToolError::new("internal_error", "运行导出插件任务异常结束"))?
                    .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(resp).unwrap_or(Value::Null),
                    ))
                }
                "delete" => {
                    let pid = parse_rig_id(args, "projectId")?;
                    let rig = state.rig.clone();
                    let outcome = tokio::task::spawn_blocking(move || rig.delete_project(&pid))
                        .await
                        .map_err(|_| ToolError::new("internal_error", "删除 SoulRig 工程任务异常结束"))?
                        .map_err(map_rig_service_tool_error)?;
                    Ok(ToolOutput::data(
                        serde_json::to_value(outcome).unwrap_or(Value::Null),
                    ))
                }
                other => Err(ToolError::new(
                    "invalid_request",
                    format!("不支持的 SoulRig 工程动作：{other}"),
                )),
            }
        }
        other => Err(ToolError::new("unknown_tool", format!("没有这个工具：{other}"))),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn strip_template_html(root: &mut Value) -> bool {
    let Some(templates) = root
        .get_mut("data")
        .and_then(|d| d.get_mut("templates"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut stripped = false;
    for item in templates.iter_mut() {
        if let Some(obj) = item.as_object_mut() {
            if obj.remove("html").is_some() {
                stripped = true;
            }
        }
    }
    stripped
}

fn strip_oversized_audio_base64(root: &mut Value) -> bool {
    let Some(data) = root.get_mut("data").and_then(Value::as_object_mut) else {
        return false;
    };
    let mut stripped = false;
    for field in [
        "wavBase64",
        "midBase64",
        "audioBase64",
        "psdBase64",
        "gifBase64",
        "imageBase64",
    ] {
        let oversized_len = data
            .get(field)
            .and_then(Value::as_str)
            .filter(|s| s.len() > 200)
            .map(str::len);
        if let Some(len) = oversized_len {
            data.remove(field);
            data.insert(format!("{field}Omitted"), json!(true));
            data.insert(format!("{field}Chars"), json!(len));
            stripped = true;
        }
    }
    stripped
}

fn prune_value(value: &mut Value, max_str_chars: usize, max_array_len: usize) {
    match value {
        Value::Array(arr) => {
            if arr.len() > max_array_len {
                arr.truncate(max_array_len);
            }
            for item in arr.iter_mut() {
                prune_value(item, max_str_chars, max_array_len);
            }
        }
        Value::Object(map) => {
            let drop_keys: Vec<String> = map
                .iter()
                .filter_map(|(k, v)| {
                    if matches!(
                        k.as_str(),
                        "html"
                            | "rawHtml"
                            | "jpegBase64"
                            | "base64"
                            | "wavBase64"
                            | "midBase64"
                            | "audioBase64"
                            | "psdBase64"
                            | "gifBase64"
                            | "imageBase64"
                    ) && v.as_str().is_some_and(|s| s.len() > 200)
                    {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for key in drop_keys {
                map.remove(&key);
            }
            for v in map.values_mut() {
                prune_value(v, max_str_chars, max_array_len);
            }
        }
        Value::String(s) => {
            if s.chars().count() > max_str_chars {
                *s = truncate_chars(s, max_str_chars);
            }
        }
        _ => {}
    }
}

fn mark_truncated(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("truncated".to_owned(), json!(true));
        obj.insert("hint".to_owned(), json!(TRUNCATION_HINT));
    }
}

fn try_encode_under_limit(value: &Value) -> Option<String> {
    if let Ok(pretty) = serde_json::to_string_pretty(value) {
        if pretty.len() <= MAX_TOOL_TEXT_BYTES {
            return Some(pretty);
        }
    }
    if let Ok(compact) = serde_json::to_string(value) {
        if compact.len() <= MAX_TOOL_TEXT_BYTES {
            return Some(compact);
        }
    }
    None
}

/// 将工具输出序列化为 ≤ 60,000 字节的 **100% 合法 JSON**：
/// 优先裁剪 `data.templates[*].html`，其次渐进精简大数组与大字符串，
/// 极端超长时退回紧凑结构化摘要包，绝不暴力字节截断破坏 JSON 语法。
fn serialize_tool_payload(payload: &Value) -> String {
    let raw_pretty = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{\"ok\":false}".to_owned());
    if raw_pretty.len() <= MAX_TOOL_TEXT_BYTES {
        return raw_pretty;
    }
    let original_bytes = raw_pretty.len();

    let mut working = payload.clone();
    if strip_template_html(&mut working) {
        mark_truncated(&mut working);
        if let Some(encoded) = try_encode_under_limit(&working) {
            return encoded;
        }
    }

    if strip_oversized_audio_base64(&mut working) {
        mark_truncated(&mut working);
        if let Some(encoded) = try_encode_under_limit(&working) {
            return encoded;
        }
    }

    for (max_str_chars, max_array_len) in [(2000usize, 32usize), (500, 12), (120, 4)] {
        let mut candidate = working.clone();
        prune_value(&mut candidate, max_str_chars, max_array_len);
        mark_truncated(&mut candidate);
        if let Some(encoded) = try_encode_under_limit(&candidate) {
            return encoded;
        }
    }

    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if let Some(err) = payload.get("error").and_then(Value::as_object) {
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 64))
            .unwrap_or_else(|| "internal_error".to_owned());
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .map(|s| truncate_chars(s, 500))
            .unwrap_or_else(|| "响应过长已精简".to_owned());
        let fallback = json!({
            "ok": false,
            "truncated": true,
            "hint": TRUNCATION_HINT,
            "error": { "code": code, "message": message },
            "originalBytes": original_bytes,
        });
        return serde_json::to_string_pretty(&fallback).unwrap_or_else(|_| "{\"ok\":false,\"truncated\":true}".to_owned());
    }

    let data = payload.get("data").unwrap_or(&Value::Null);
    let summary = match data {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().take(20).cloned().collect();
            json!({
                "dataType": "object",
                "keyCount": map.len(),
                "keys": keys,
                "originalBytes": original_bytes,
            })
        }
        Value::Array(arr) => json!({
            "dataType": "array",
            "itemCount": arr.len(),
            "originalBytes": original_bytes,
        }),
        Value::String(s) => json!({
            "dataType": "string",
            "preview": truncate_chars(s, 500),
            "originalBytes": original_bytes,
        }),
        _ => json!({
            "dataType": "value",
            "originalBytes": original_bytes,
        }),
    };
    let fallback = json!({
        "ok": ok,
        "truncated": true,
        "hint": TRUNCATION_HINT,
        "summary": summary,
    });
    serde_json::to_string_pretty(&fallback).unwrap_or_else(|_| "{\"ok\":false,\"truncated\":true}".to_owned())
}

fn tool_result(output: Result<ToolOutput, ToolError>) -> Value {
    let (payload, images, is_error) = match output {
        Ok(output) => (json!({"ok": !output.is_error, "data": output.data}), output.images, output.is_error),
        Err(error) => (json!({"ok": false, "error": {"code": error.code, "message": error.message}}), Vec::new(), true),
    };
    let text = serialize_tool_payload(&payload);
    let mut content = vec![json!({"type": "text", "text": text})];
    content.extend(images);
    json!({"content": content, "isError": is_error})
}

fn resolve_mcp_action(tool: &str, args: &Value) -> String {
    if let Some(action) = str_arg(args, "action") {
        return action.to_owned();
    }
    match tool {
        "studio_status" => "status",
        "studio_describe" => "describe",
        "studio_generate_image" => "generate",
        "studio_edit_image" => "edit",
        "studio_job_status" => "status",
        "studio_gallery" => "list",
        "studio_save_to_workspace" => "save",
        "studio_inspiration" => "search",
        "studio_generate_video" => "generate",
        "studio_render_html_animation" => "render",
        "studio_prompt_compile" => "compile",
        _ => "invoke",
    }
    .to_owned()
}

fn resolve_mcp_target(
    tool: &str,
    action: &str,
    args: &Value,
    data: Option<&Value>,
) -> (Option<String>, Option<String>) {
    let data_str = |key: &str| {
        data.and_then(|d| d.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let arg_str = |key: &str| str_arg(args, key).map(str::to_owned);

    match tool {
        "studio_gallery" | "studio_generate_image" | "studio_edit_image"
        | "studio_save_to_workspace" | "studio_job_status" => {
            let tid = data_str("jobId")
                .or_else(|| arg_str("jobId"))
                .or_else(|| arg_str("assetId"));
            (Some("gallery".to_owned()), tid)
        }
        "studio_canvas_design" => {
            let session = arg_str("session").unwrap_or_else(|| "default".to_owned());
            (Some("canvas".to_owned()), Some(session))
        }
        "studio_video_project" => {
            let tid = arg_str("projectId")
                .or_else(|| data_str("id"))
                .or_else(|| data.and_then(|d| d.get("project")).and_then(|p| p.get("id")).and_then(Value::as_str).map(str::to_owned));
            (Some("video".to_owned()), tid)
        }
        "studio_generate_video" | "studio_render_html_animation" => {
            let tid = arg_str("attachToProjectId").or_else(|| data_str("jobId"));
            (Some("video".to_owned()), tid)
        }
        "studio_midi_project" => {
            if action == "send_to_video" {
                let tid = arg_str("videoProjectId")
                    .or_else(|| data.and_then(|d| d.get("videoProject")).and_then(|p| p.get("id")).and_then(Value::as_str).map(str::to_owned))
                    .or_else(|| arg_str("projectId"));
                (Some("video".to_owned()), tid)
            } else {
                let tid = arg_str("projectId").or_else(|| data_str("id"));
                (Some("midi".to_owned()), tid)
            }
        }
        "studio_storyboard" => {
            if action == "assemble" {
                if let Some(vid) = data_str("videoProjectId") {
                    return (Some("video".to_owned()), Some(vid));
                }
            }
            let tid = arg_str("projectId")
                .or_else(|| data_str("id"))
                .or_else(|| data.and_then(|d| d.get("storyboard")).and_then(|s| s.get("id")).and_then(Value::as_str).map(str::to_owned));
            (Some("storyboard".to_owned()), tid)
        }
        "studio_rig_project" => {
            if action == "push_to_video" {
                if let Some(vid) = data_str("videoProjectId").or_else(|| arg_str("videoProjectId")) {
                    return (Some("video".to_owned()), Some(vid));
                }
            }
            let tid = arg_str("projectId")
                .or_else(|| arg_str("pluginId"))
                .or_else(|| {
                    data.and_then(|d| d.get("project"))
                        .and_then(|p| p.get("id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .or_else(|| data_str("id"));
            (Some("rig".to_owned()), tid)
        }
        _ => (None, None),
    }
}

fn build_mcp_summary(
    tool: &str,
    action: &str,
    args: &Value,
    output: &Result<ToolOutput, ToolError>,
) -> String {
    let base = match (tool, action) {
        ("studio_status", _) => "检查 Creative Studio Core 运行状态".to_owned(),
        ("studio_describe", _) => "查询渠道列表与画幅能力配置".to_owned(),
        ("studio_generate_image", _) => "提交云端图像生成任务".to_owned(),
        ("studio_edit_image", _) => "提交参考图编辑任务".to_owned(),
        ("studio_job_status", _) => "查询异步任务进度与产物".to_owned(),
        ("studio_gallery", _) => "浏览作品图库列表".to_owned(),
        ("studio_save_to_workspace", _) => "将作品另存到工作区目录".to_owned(),
        ("studio_inspiration", _) => "检索内置灵感提示词库".to_owned(),
        ("studio_generate_video", _) => "提交云端视频生成任务".to_owned(),
        ("studio_render_html_animation", "list_templates") => "查看内置 HTML 代码动画模板".to_owned(),
        ("studio_render_html_animation", _) => "提交 HTML 代码动画逐帧渲染任务".to_owned(),
        ("studio_canvas_design", "digest") => "读取设计画布摘要".to_owned(),
        ("studio_canvas_design", "get") => "读取设计画布完整状态".to_owned(),
        ("studio_canvas_design", "push") => "向无限设计画布推送排版节点".to_owned(),
        ("studio_prompt_compile", _) => "编译提示词工坊模板".to_owned(),
        ("studio_video_project", "list") => "列举视频剪辑工程".to_owned(),
        ("studio_video_project", "create") => {
            let name = str_arg(args, "name").unwrap_or("未命名视频工程");
            format!("创建视频剪辑工程「{name}」")
        }
        ("studio_video_project", "get") => "读取视频剪辑工程详情".to_owned(),
        ("studio_video_project", "delete") => "删除视频剪辑工程".to_owned(),
        ("studio_video_project", "attach_gallery") => "向视频工程 V1 轨道导入图库素材".to_owned(),
        ("studio_video_project", "attach_pip") => "向视频工程 V2 画中画轨道添加图库贴纸".to_owned(),
        ("studio_video_project", "edit") => {
            let op = args
                .get("edit")
                .and_then(|e| e.get("operation"))
                .and_then(Value::as_str)
                .unwrap_or("edit");
            format!("对视频工程执行 {op} 剪辑编辑")
        }
        ("studio_video_project", "undo") => "撤回视频工程上一次编辑".to_owned(),
        ("studio_video_project", "redo") => "重做视频工程编辑".to_owned(),
        ("studio_video_project", "export_srt") => "导出视频工程 SRT 字幕".to_owned(),
        ("studio_video_project", "tts_voiceover") => "合成 TTS 配音并写入视频工程音轨与字幕轨".to_owned(),
        ("studio_video_project", "export") => "触发视频工程导出任务".to_owned(),
        ("studio_midi_project", "templates") => "查看内置 MIDI 编曲风格模板".to_owned(),
        ("studio_midi_project", "list") => "列举 MIDI 编曲工程".to_owned(),
        ("studio_midi_project", "create") => {
            let name = str_arg(args, "name").unwrap_or("新 MIDI 工程");
            format!("创建 MIDI 编曲工程「{name}」")
        }
        ("studio_midi_project", "get") => "读取 MIDI 编曲工程详情".to_owned(),
        ("studio_midi_project", "edit") => {
            let op = args
                .get("edit")
                .and_then(|e| e.get("operation"))
                .and_then(Value::as_str)
                .unwrap_or("edit");
            format!("对 MIDI 工程执行 {op} 编曲操作")
        }
        ("studio_midi_project", "undo") => "撤回 MIDI 工程编辑".to_owned(),
        ("studio_midi_project", "redo") => "重做 MIDI 工程编辑".to_owned(),
        ("studio_midi_project", "render_wav") => "本地合成 MIDI 配乐 WAV".to_owned(),
        ("studio_midi_project", "send_to_video") => "将 MIDI 配乐合成并注入视频工程 A1 音轨".to_owned(),
        ("studio_midi_project", "export_mid") => "导出标准 SMF MIDI 文件".to_owned(),
        ("studio_midi_project", "import_mid") => "导入外部 SMF MIDI 文件".to_owned(),
        ("studio_midi_project", "delete") => "删除 MIDI 编曲工程".to_owned(),
        ("studio_storyboard", "list") => "列举剧本分镜工程".to_owned(),
        ("studio_storyboard", "create") => {
            let title = str_arg(args, "title").unwrap_or("未命名分镜");
            format!("从剧本拆镜创建分镜工程「{title}」")
        }
        ("studio_storyboard", "get") => "读取分镜工程详情".to_owned(),
        ("studio_storyboard", "update") => "更新分镜脚本与镜头参数".to_owned(),
        ("studio_storyboard", "bind_shot") => "为分镜镜头绑定图库素材".to_owned(),
        ("studio_storyboard", "assemble") => "将分镜工程一键装配成视频工程".to_owned(),
        ("studio_storyboard", "delete") => "删除分镜工程".to_owned(),
        ("studio_rig_project", "list") => "列举 SoulRig 角色绑定工程".to_owned(),
        ("studio_rig_project", "get") => "读取 SoulRig 角色绑定工程详情".to_owned(),
        ("studio_rig_project", "create_demo") => {
            let name = str_arg(args, "name").unwrap_or("SoulRig 演示角色");
            format!("创建 SoulRig 演示角色工程「{name}」")
        }
        ("studio_rig_project", "import_psd") => {
            let name = str_arg(args, "name").unwrap_or("导入 PSD 角色");
            format!("导入 PSD 并自动绑定角色「{name}」")
        }
        ("studio_rig_project", "decompose_image") => {
            let name = str_arg(args, "name").unwrap_or("单图拆层角色");
            format!("单图自动拆层并一键绑定角色「{name}」")
        }
        ("studio_rig_project", "auto_rig") => "重跑 SoulRig 自动绑定".to_owned(),
        ("studio_rig_project", "update_layer") => "更新 SoulRig 图层语义与遮罩属性".to_owned(),
        ("studio_rig_project", "update_params") => "更新 SoulRig 角色绑定参数".to_owned(),
        ("studio_rig_project", "update_physics") => "调整 SoulRig 物理摆锤参数".to_owned(),
        ("studio_rig_project", "export_soulrig") => "导出 *.soulrig 开放角色容器".to_owned(),
        ("studio_rig_project", "export_psd") => "导出标准分层 PSD 文件".to_owned(),
        ("studio_rig_project", "export_gif") => "渲染并导出 SoulRig 物理动画预览 GIF".to_owned(),
        ("studio_rig_project", "list_motions") => "查看 SoulRig 内置 3D 自由动作编舞列表".to_owned(),
        ("studio_rig_project", "render_motion_gif") => {
            "渲染 SoulRig 3D 自由动作 / 多动作串烧 GIF".to_owned()
        }
        ("studio_rig_project", "push_to_video") => "推送 SoulRig 角色动画资产至视频工程".to_owned(),
        ("studio_rig_project", "list_plugins") => "查看 SoulRig 热加载插件列表".to_owned(),
        ("studio_rig_project", "reload_plugins") => "零重启热重载 SoulRig 插件目录".to_owned(),
        ("studio_rig_project", "toggle_plugin") => "切换 SoulRig 插件启停状态".to_owned(),
        ("studio_rig_project", "run_exporter_plugin") => "运行 SoulRig 导出器插件".to_owned(),
        ("studio_rig_project", "delete") => "删除 SoulRig 角色绑定工程".to_owned(),
        _ => format!("调用 {tool} ({action})"),
    };

    match output {
        Ok(out) if !out.is_error => base,
        Ok(_) => format!("{base}（任务未成功）"),
        Err(err) => format!("{base}（失败：{}）", err.message),
    }
}

fn record_mcp_activity(
    state: &AppState,
    tool: &str,
    args: &Value,
    output: &Result<ToolOutput, ToolError>,
    duration_ms: u64,
) {
    let action = resolve_mcp_action(tool, args);
    let ok = matches!(output, Ok(out) if !out.is_error);
    let data = output.as_ref().ok().map(|out| &out.data);
    let (target_kind, target_id) = resolve_mcp_target(tool, &action, args, data);
    let summary = build_mcp_summary(tool, &action, args, output);
    state.activity.record(
        "mcp-http",
        tool,
        action,
        summary,
        target_kind,
        target_id,
        ok,
        duration_ms,
    );
}

async fn handle_message(state: &AppState, message: &Value) -> Option<Value> {
    let id = message.get("id").cloned().filter(|id| !id.is_null());
    let Some(method) = message.get("method").and_then(Value::as_str).filter(|_| message.get("jsonrpc") == Some(&json!("2.0"))) else {
        return id.map(|id| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32600, "message": "Invalid Request"}}));
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result: Result<Value, (i64, String)> = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = PROTOCOLS.iter().find(|candidate| **candidate == requested).copied().unwrap_or(PROTOCOLS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "creative-studio", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Creative Studio（原生 Rust 创作工作台）。先 studio_status 确认 Core 在线，再 studio_describe 拿 profileId / size；出图、编辑与云端视频可能计费，仅在用户明确要求时调用。",
            }))
        }
        "notifications/initialized" | "notifications/cancelled" => return None,
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tool_definitions()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
            let known = tool_definitions()
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool.get("name").and_then(Value::as_str) == Some(name.as_str())));
            if known {
                let args = params.get("arguments").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
                let started = std::time::Instant::now();
                let output = call_tool(state, &name, &args).await;
                // 微秒级完成的本地调用向上保底为 1ms，避免活动账本中出现误导性的 0ms 耗时（保持 u64 schema 兼容）。
                let elapsed = started.elapsed();
                let elapsed_ms = (elapsed.as_millis() as u64).max(1);
                record_mcp_activity(state, &name, &args, &output, elapsed_ms);
                Ok(tool_result(output))
            } else {
                Err((-32602, format!("Unknown tool: {name}")))
            }
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };
    let id = id?;
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    })
}

pub(crate) async fn mcp_post(State(state): State<AppState>, body: Bytes) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}))).into_response();
        }
    };
    let reply = if let Value::Array(batch) = &parsed {
        if batch.is_empty() || batch.len() > MAX_JSONRPC_BATCH {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": {
                        "code": -32600,
                        "message": if batch.is_empty() {
                            "Invalid Request: empty batch"
                        } else {
                            "Invalid Request: JSON-RPC batch exceeds maximum of 32 items"
                        }
                    }
                })),
            )
                .into_response();
        }
        let mut replies = Vec::new();
        for message in batch {
            if let Some(reply) = handle_message(&state, message).await {
                replies.push(reply);
            }
        }
        (!replies.is_empty()).then_some(Value::Array(replies))
    } else {
        handle_message(&state, &parsed).await
    };
    match reply {
        Some(reply) => (StatusCode::OK, Json(reply)).into_response(),
        // 只有通知 / 响应：按 Streamable HTTP 规范回 202，无正文。
        None => StatusCode::ACCEPTED.into_response(),
    }
}

/// 不提供服务端推送流（SSE）：GET 明确回 405，客户端据此只走 POST。
pub(crate) async fn mcp_get() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn tool_surface_is_shared_with_the_stdio_leg() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools.as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "studio_status",
                "studio_describe",
                "studio_generate_image",
                "studio_edit_image",
                "studio_job_status",
                "studio_gallery",
                "studio_save_to_workspace",
                "studio_inspiration",
                "studio_generate_video",
                "studio_render_html_animation",
                "studio_video_project",
                "studio_canvas_design",
                "studio_prompt_compile",
                "studio_midi_project",
                "studio_storyboard",
                "studio_rig_project"
            ]
        );
        assert!(tools.as_array().unwrap().iter().all(|tool| tool["inputSchema"]["type"] == "object"));
    }

    #[test]
    fn reference_sniffing_rejects_gif_and_unknown() {
        assert_eq!(sniff_reference(&[0x89, b'P', b'N', b'G', 0, 0]), Some("image/png"));
        assert_eq!(sniff_reference(b"GIF89a"), None);
        assert_eq!(sniff_reference(b"hello"), None);
    }

    #[test]
    fn serialize_tool_payload_strips_template_html_and_stays_valid_json() {
        let big_html = "<div>".repeat(2_000);
        let templates: Vec<Value> = (0..10)
            .map(|i| {
                json!({
                    "id": format!("tpl-{i}"),
                    "name": format!("模板 {i}"),
                    "category": "title",
                    "description": "测试模板",
                    "width": 1280,
                    "height": 720,
                    "fps": 30,
                    "durationMs": 4000,
                    "html": big_html,
                })
            })
            .collect();
        let payload = json!({ "ok": true, "data": { "templates": templates } });
        let text = serialize_tool_payload(&payload);
        assert!(text.len() <= MAX_TOOL_TEXT_BYTES);
        let parsed: Value = serde_json::from_str(&text).expect("must be valid JSON");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["hint"], TRUNCATION_HINT);
        let arr = parsed["data"]["templates"].as_array().unwrap();
        assert_eq!(arr.len(), 10);
        assert_eq!(arr[0]["id"], "tpl-0");
        assert_eq!(arr[0]["durationMs"], 4000);
        assert!(arr[0].get("html").is_none());
    }

    #[test]
    fn serialize_tool_payload_prunes_large_arrays_and_falls_back_cleanly() {
        let items: Vec<Value> = (0..200)
            .map(|i| json!({ "id": i, "note": "x".repeat(600) }))
            .collect();
        let payload = json!({ "ok": true, "data": { "items": items } });
        let text = serialize_tool_payload(&payload);
        assert!(text.len() <= MAX_TOOL_TEXT_BYTES);
        let parsed: Value = serde_json::from_str(&text).expect("pruned array must be valid JSON");
        assert_eq!(parsed["truncated"], true);
        assert!(parsed["data"]["items"].as_array().unwrap().len() <= 32);

        let mut huge_flat = serde_json::Map::new();
        for i in 0..5000 {
            huge_flat.insert(format!("key_{i:05}"), json!("v".repeat(20)));
        }
        let fallback_text = serialize_tool_payload(&json!({ "ok": true, "data": Value::Object(huge_flat) }));
        assert!(fallback_text.len() <= MAX_TOOL_TEXT_BYTES);
        let fallback_parsed: Value = serde_json::from_str(&fallback_text).expect("fallback must be valid JSON");
        assert_eq!(fallback_parsed["truncated"], true);
        assert_eq!(fallback_parsed["summary"]["keyCount"], 5000);
    }

    #[test]
    fn parse_canvas_session_validates_strict_charset_and_length() {
        assert_eq!(parse_canvas_session(&json!({})).unwrap(), "default");
        assert_eq!(parse_canvas_session(&json!({"session": "board_01.v2-a"})).unwrap(), "board_01.v2-a");
        assert!(parse_canvas_session(&json!({"session": ""})).is_err());
        assert!(parse_canvas_session(&json!({"session": "../etc"})).is_err());
        assert!(parse_canvas_session(&json!({"session": "a/b"})).is_err());
        assert!(parse_canvas_session(&json!({"session": "has space"})).is_err());
        assert!(parse_canvas_session(&json!({"session": "a".repeat(129)})).is_err());
    }

    #[test]
    fn video_project_tool_schema_and_project_id_guard_support_undo_redo_and_nle_ops() {
        let tools = tool_definitions();
        let video_tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "studio_video_project")
            .expect("studio_video_project must exist in shared tools.json");
        let actions: Vec<&str> = video_tool["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(actions.contains(&"undo"));
        assert!(actions.contains(&"redo"));

        let description = video_tool["description"].as_str().unwrap();
        let edit_desc = video_tool["inputSchema"]["properties"]["edit"]["description"]
            .as_str()
            .unwrap();
        for op in ["duplicate_clip", "set_clip_mute", "move_overlay", "update_audio"] {
            assert!(description.contains(op), "tool description missing {op}");
            assert!(edit_desc.contains(op), "edit description missing {op}");
        }
        assert!(edit_desc.contains("operation"));

        assert_eq!(parse_video_project_id(&json!({"projectId": "proj-1"})).unwrap(), "proj-1");
        for bad in ["", "   ", ".", "..", "../secret", "a/b", "a\\b", "a?b", "a#b", "a..b"] {
            assert!(
                parse_video_project_id(&json!({"projectId": bad})).is_err(),
                "expected invalid projectId for {bad:?}"
            );
        }
        assert!(parse_video_project_id(&json!({"projectId": "p".repeat(129)})).is_err());
    }

    #[test]
    fn midi_project_tool_schema_guard_and_audio_truncation() {
        let tools = tool_definitions();
        let midi_tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "studio_midi_project")
            .expect("studio_midi_project must exist in shared tools.json");
        let actions: Vec<&str> = midi_tool["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            actions,
            [
                "templates",
                "list",
                "create",
                "get",
                "edit",
                "undo",
                "redo",
                "render_wav",
                "send_to_video",
                "export_mid",
                "import_mid",
                "delete"
            ]
        );
        let edit_desc = midi_tool["inputSchema"]["properties"]["edit"]["description"]
            .as_str()
            .unwrap();
        for op in [
            "set_meta",
            "add_track",
            "update_track",
            "remove_track",
            "add_notes",
            "update_note",
            "remove_notes",
            "clear_track",
            "replace_tracks",
        ] {
            assert!(edit_desc.contains(op), "midi edit description missing {op}");
        }
        for inst in [
            "moonlight_piano",
            "celesta_box",
            "warm_pad",
            "electric_piano",
            "pluck_harp",
            "synth_bass",
            "string_ensemble",
            "drum_kit",
        ] {
            assert!(edit_desc.contains(inst), "midi edit description missing instrument {inst}");
        }

        assert_eq!(parse_midi_project_id(&json!({"projectId": "midi-1"})).unwrap(), "midi-1");
        for bad in ["", "   ", ".", "..", "../secret", "a/b", "a\\b", "a?b", "a#b", "a..b"] {
            assert!(parse_midi_project_id(&json!({"projectId": bad})).is_err());
        }

        // 超过 60KB 的 wavBase64 应精准剥离大字段并保留节拍与采样率元数据
        let huge_wav = "A".repeat(80_000);
        let payload = json!({
            "ok": true,
            "data": {
                "wavBase64": huge_wav,
                "wavBytes": 60_000,
                "sampleRate": 44100,
                "channels": 2,
                "durationMs": 4000,
                "beatMarkersMs": [0, 500, 1000, 1500, 2000, 2500, 3000, 3500],
            }
        });
        let text = serialize_tool_payload(&payload);
        assert!(text.len() <= MAX_TOOL_TEXT_BYTES);
        let parsed: Value = serde_json::from_str(&text).expect("must be valid JSON");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["data"]["sampleRate"], 44100);
        assert_eq!(parsed["data"]["durationMs"], 4000);
        assert_eq!(parsed["data"]["beatMarkersMs"].as_array().unwrap().len(), 8);
        assert_eq!(parsed["data"]["wavBase64Omitted"], true);
        assert!(parsed["data"].get("wavBase64").is_none());
    }

    #[tokio::test]
    async fn mcp_http_leg_drives_studio_midi_project_end_to_end() {
        let dir = std::env::temp_dir().join(format!("studio-mcp-midi-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: Some(video_routes::state_from_core(core.clone()).unwrap()),
            midi: Arc::new(midi_routes::MidiService::open_at(dir.clone()).unwrap()),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(dir.clone()).unwrap(),
            ),
            rig: Arc::new(rig_routes::RigService::open_at(dir.clone()).unwrap()),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };

        let tpl_out = call_tool(&state, "studio_midi_project", &json!({ "action": "templates" }))
            .await
            .unwrap();
        let tpl_id = tpl_out.data["templates"][0]["id"].as_str().unwrap().to_owned();

        let created = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "create", "name": "MCP 编曲实测", "bpm": 100, "templateId": tpl_id }),
        )
        .await
        .unwrap();
        let pid = created.data["id"].as_str().unwrap().to_owned();

        let edited = call_tool(
            &state,
            "studio_midi_project",
            &json!({
                "action": "edit",
                "projectId": pid,
                "edit": { "operation": "set_meta", "bpm": 128 }
            }),
        )
        .await
        .unwrap();
        assert_eq!(edited.data["bpm"], 128.0);

        let undone = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "undo", "projectId": pid }),
        )
        .await
        .unwrap();
        assert_eq!(undone.data["bpm"], 100.0);

        let redone = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "redo", "projectId": pid }),
        )
        .await
        .unwrap();
        assert_eq!(redone.data["bpm"], 128.0);

        // render_wav 返回后经过 tool_result 60KB 保护仍为合法 JSON 且保留节拍点
        let wav_call = tool_result(
            call_tool(&state, "studio_midi_project", &json!({ "action": "render_wav", "projectId": pid })).await,
        );
        assert_eq!(wav_call["isError"], false);
        let wav_text = wav_call["content"][0]["text"].as_str().unwrap();
        assert!(wav_text.len() <= MAX_TOOL_TEXT_BYTES);
        let wav_parsed: Value = serde_json::from_str(wav_text).unwrap();
        assert_eq!(wav_parsed["ok"], true);
        assert!(wav_parsed["data"]["durationMs"].as_u64().unwrap() > 0);
        assert!(wav_parsed["data"]["beatMarkersMs"].is_array());

        // export_mid & import_mid 往返
        let exp = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "export_mid", "projectId": pid }),
        )
        .await
        .unwrap();
        let mid_b64 = exp.data["midBase64"].as_str().unwrap().to_owned();
        assert!(!mid_b64.is_empty());

        let imp = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "import_mid", "name": "MCP 导入曲", "midBase64": mid_b64 }),
        )
        .await
        .unwrap();
        let imp_id = imp.data["id"].as_str().unwrap().to_owned();
        assert_eq!(imp.data["name"], "MCP 导入曲");

        // path traversal guard
        let bad = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "get", "projectId": "../escape" }),
        )
        .await;
        assert!(bad.is_err());

        let del = call_tool(
            &state,
            "studio_midi_project",
            &json!({ "action": "delete", "projectId": imp_id }),
        )
        .await
        .unwrap();
        assert_eq!(del.data["deleted"], true);

        drop(state);
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_tool_call_activity_reports_at_least_one_millisecond() {
        let dir = std::env::temp_dir().join(format!("studio-mcp-dur-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: None,
            midi: Arc::new(midi_routes::MidiService::open_at(dir.clone()).unwrap()),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(dir.clone()).unwrap(),
            ),
            rig: Arc::new(rig_routes::RigService::open_at(dir.clone()).unwrap()),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };

        let reply = handle_message(
            &state,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "studio_status", "arguments": {} }
            }),
        )
        .await
        .expect("tools/call must reply");
        assert!(reply.get("result").is_some());

        let entries = state.activity.list_recent(5, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool, "studio_status");
        assert!(
            entries[0].duration_ms >= 1,
            "微秒级 MCP 调用在活动账本中应保底展示 >=1ms 而非 0ms，实际={}",
            entries[0].duration_ms
        );

        drop(state);
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_http_leg_drives_studio_rig_project_end_to_end_with_security_guards() {
        let dir = std::env::temp_dir().join(format!("studio-mcp-rig-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: Some(video_routes::state_from_core(core.clone()).unwrap()),
            midi: Arc::new(midi_routes::MidiService::open_at(dir.clone()).unwrap()),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(dir.clone()).unwrap(),
            ),
            rig: Arc::new(rig_routes::RigService::open_at(dir.clone()).unwrap()),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };

        // 1. 核对第 16 个工具 schema 与 18 个 action
        let tools = tool_definitions();
        assert_eq!(tools.as_array().unwrap().len(), 16);
        let rig_tool = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "studio_rig_project")
            .expect("studio_rig_project must exist in shared tools.json");
        let actions: Vec<&str> = rig_tool["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(actions.len(), 20);
        assert_eq!(
            actions,
            [
                "list",
                "get",
                "create_demo",
                "import_psd",
                "decompose_image",
                "auto_rig",
                "update_layer",
                "update_params",
                "update_physics",
                "export_soulrig",
                "export_psd",
                "export_gif",
                "list_motions",
                "render_motion_gif",
                "push_to_video",
                "list_plugins",
                "reload_plugins",
                "toggle_plugin",
                "run_exporter_plugin",
                "delete"
            ]
        );

        // 2. HTTP 腿严格拒读本机 psdPath（包括非字符串 / 空字符串 / 数组 / 数字 / 对象）
        for bad_psd_path in [
            json!("C:/Windows/win.ini"),
            json!(""),
            json!(123),
            json!(["/etc/passwd"]),
            json!({ "path": "a.psd" }),
        ] {
            let blocked_path = call_tool(
                &state,
                "studio_rig_project",
                &json!({ "action": "import_psd", "psdPath": bad_psd_path }),
            )
            .await;
            assert!(blocked_path.is_err(), "expected psdPath={bad_psd_path} to be rejected");
            assert!(blocked_path.err().unwrap().message.contains("HTTP 通道不读取本机路径"));
        }

        // 3. 路径穿越与 Windows 保留设备名拦截（projectId / layerId / pluginId / fileName）
        for bad in ["../escape", "a/b", "a\\b", "..", ".", "CON", "NUL", "COM1", "lpt9.json"] {
            assert!(
                call_tool(&state, "studio_rig_project", &json!({ "action": "get", "projectId": bad }))
                    .await
                    .is_err(),
                "expected bad projectId {bad:?} to be rejected"
            );
        }

        // 4. 创建演示角色并验证详情字段
        let demo = call_tool(
            &state,
            "studio_rig_project",
            &json!({ "action": "create_demo", "name": "MCP 砚青角色", "presetId": "yanqing-slow-hair-preset" }),
        )
        .await
        .unwrap();
        let pid = demo.data["project"]["id"].as_str().unwrap().to_owned();
        assert_eq!(demo.data["project"]["name"], "MCP 砚青角色");
        assert_eq!(demo.data["project"]["presetId"], "yanqing-slow-hair-preset");
        assert!(demo.data["project"]["stats"]["layerCount"].as_u64().unwrap() >= 10);
        let first_layer_id = demo.data["project"]["layers"][0]["id"].as_str().unwrap().to_owned();

        // 5. 更新图层 / 参数 / 物理参数（含非法 Inf 拦截）
        let updated_layer = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "update_layer",
                "projectId": pid,
                "layerId": first_layer_id,
                "opacity": 0.75,
                "visible": true,
                "invertMask": true
            }),
        )
        .await
        .unwrap();
        assert!((updated_layer.data["project"]["layers"][0]["opacity"].as_f64().unwrap() - 0.75).abs() < 1e-4);
        assert_eq!(updated_layer.data["project"]["layers"][0]["invertMask"], true);

        let updated_params = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "update_params",
                "projectId": pid,
                "values": { "ParamAngleX": 999.0 }
            }),
        )
        .await
        .unwrap();
        let angle_x = updated_params.data["project"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "ParamAngleX")
            .unwrap();
        assert_eq!(angle_x["value"], 40.0);
        assert_eq!(angle_x["default"], 0.0, "update_params 不得修改出厂 default");

        let updated_phys = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "update_physics",
                "projectId": pid,
                "stiffness": 1.6,
                "damping": 4.2,
                "wind": 0.35,
                "gravity": 1.1
            }),
        )
        .await
        .unwrap();
        let p0 = &updated_phys.data["project"]["physicsGroups"][0];
        assert!((p0["stiffness"].as_f64().unwrap() - 1.6).abs() < 1e-4);
        assert!((p0["damping"].as_f64().unwrap() - 4.2).abs() < 1e-4);
        assert!((p0["wind"].as_f64().unwrap() - 0.35).abs() < 1e-4);

        // 6. 导出 soulrig / psd / gif（含图库入库与内联预览 image block）
        let exp_rig = call_tool(
            &state,
            "studio_rig_project",
            &json!({ "action": "export_soulrig", "projectId": pid }),
        )
        .await
        .unwrap();
        assert_eq!(exp_rig.data["crc32Hex"].as_str().unwrap().len(), 8);
        assert!(std::path::Path::new(exp_rig.data["savedPath"].as_str().unwrap()).is_file());

        let exp_psd = call_tool(
            &state,
            "studio_rig_project",
            &json!({ "action": "export_psd", "projectId": pid }),
        )
        .await
        .unwrap();
        assert!(exp_psd.data["layerCount"].as_u64().unwrap() >= 10);
        assert!(std::path::Path::new(exp_psd.data["savedPath"].as_str().unwrap()).is_file());

        let exp_gif = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "export_gif",
                "projectId": pid,
                "motion": "blink_smile",
                "width": 128,
                "height": 160,
                "fps": 8,
                "frames": 6,
                "saveToGallery": true
            }),
        )
        .await
        .unwrap();
        assert!(exp_gif.data["jobId"].as_str().is_some());
        assert!(exp_gif.data["assetId"].as_str().is_some());
        assert!(!exp_gif.images.is_empty(), "export_gif 应附带内联预览图 block");

        // saveToGallery=false 时与 stdio 腿对称：不附带内联图块并如实返回 savedPath + previewNote
        let exp_gif_no_gallery = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "export_gif",
                "projectId": pid,
                "motion": "idle_breath",
                "width": 128,
                "height": 160,
                "fps": 8,
                "frames": 6,
                "saveToGallery": false
            }),
        )
        .await
        .unwrap();
        assert!(exp_gif_no_gallery.data.get("jobId").is_none());
        assert!(exp_gif_no_gallery.images.is_empty());
        assert!(exp_gif_no_gallery.data["previewNote"].as_str().is_some());
        assert!(std::path::Path::new(exp_gif_no_gallery.data["savedPath"].as_str().unwrap()).is_file());

        // 6b. SoulRig v4 13 套 3D 动作列表与动作 GIF 渲染（含 heart_hands + ambientPreset，HTTP 腿对称验真且绝不塞入 gifBase64）
        let motions_list = call_tool(&state, "studio_rig_project", &json!({ "action": "list_motions" }))
            .await
            .unwrap();
        let listed_motions = motions_list.data["motions"].as_array().unwrap();
        assert_eq!(listed_motions.len(), 13);
        for expected_id in ["wave_hello", "heart_hands", "point_explain", "gentle_stretch"] {
            assert!(
                listed_motions.iter().any(|m| m["id"] == expected_id),
                "list_motions missing v4 motion {expected_id}"
            );
        }

        let motion_gif = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "render_motion_gif",
                "projectId": pid,
                "motionId": "heart_hands",
                "ambientPreset": "moonlight",
                "width": 128,
                "height": 160,
                "fps": 12,
                "saveToGallery": false
            }),
        )
        .await
        .unwrap();
        assert_eq!(motion_gif.data["motionIds"], json!(["heart_hands"]));
        assert!(motion_gif.data.get("gifBase64").is_none());
        assert!(std::path::Path::new(motion_gif.data["savedPath"].as_str().unwrap()).is_file());

        // 7. 插件列表（含 3 个内置插件：preset + exporter + soulrig-hybrid-decomposer）+ 零重启热加载新导出插件 + 执行导出（含越界 fileName 拦截）
        let plugins_list = call_tool(&state, "studio_rig_project", &json!({ "action": "list_plugins" }))
            .await
            .unwrap();
        let builtin_plugins = plugins_list.data["plugins"].as_array().unwrap();
        assert_eq!(builtin_plugins.len(), 3, "内置插件应包含 3 个（含 soulrig-hybrid-decomposer）");
        assert!(builtin_plugins.iter().any(|p| p["id"] == "soulrig-hybrid-decomposer" && p["kind"] == "decomposer"));
        let plugins_dir = std::path::PathBuf::from(plugins_list.data["pluginsDir"].as_str().unwrap());
        let custom_dir = plugins_dir.join("hot-json-exporter");
        std::fs::create_dir_all(&custom_dir).unwrap();
        std::fs::write(
            custom_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&json!({
                "id": "hot-json-exporter",
                "name": "热加载自定义导出器",
                "version": "1.0.0",
                "kind": "exporter",
                "enabled": true,
                "description": "测试零重启热加载",
                "config": { "mode": "soulrig_json", "strip_textures": true }
            }))
            .unwrap(),
        )
        .unwrap();

        let reloaded = call_tool(&state, "studio_rig_project", &json!({ "action": "reload_plugins" }))
            .await
            .unwrap();
        assert!(reloaded.data["report"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "hot-json-exporter"));

        // 拦截 fileName 路径穿越与 Windows 保留设备名
        for bad_name in ["../pwn.json", "CON", "NUL.json", "COM1.json"] {
            assert!(
                call_tool(
                    &state,
                    "studio_rig_project",
                    &json!({
                        "action": "run_exporter_plugin",
                        "projectId": pid,
                        "pluginId": "hot-json-exporter",
                        "fileName": bad_name
                    }),
                )
                .await
                .is_err(),
                "expected bad fileName {bad_name:?} to be rejected"
            );
        }

        let exported = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "run_exporter_plugin",
                "projectId": pid,
                "pluginId": "hot-json-exporter",
                "fileName": "custom-out.json"
            }),
        )
        .await
        .unwrap();
        assert!(exported.data["outcome"]["bytesWritten"].as_u64().unwrap() > 0);
        assert!(std::path::Path::new(exported.data["outcome"]["outputPath"].as_str().unwrap()).is_file());

        // toggle 禁用后再运行应被拒绝
        let toggled = call_tool(
            &state,
            "studio_rig_project",
            &json!({ "action": "toggle_plugin", "pluginId": "hot-json-exporter", "enabled": false }),
        )
        .await
        .unwrap();
        assert_eq!(toggled.data["plugin"]["enabled"], false);
        assert!(
            call_tool(
                &state,
                "studio_rig_project",
                &json!({
                    "action": "run_exporter_plugin",
                    "projectId": pid,
                    "pluginId": "hot-json-exporter"
                }),
            )
            .await
            .is_err()
        );

        // 8. 经由 handle_message 检验 activity 账本记录
        let reply = handle_message(
            &state,
            &json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "studio_rig_project",
                    "arguments": { "action": "delete", "projectId": pid }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(reply["result"]["isError"], false);
        let acts = state.activity.list_recent(5, None);
        assert!(acts.iter().any(|e| e.tool == "studio_rig_project" && e.action == "delete" && e.ok));

        drop(state);
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_http_leg_decompose_image_from_gallery_and_rejects_local_image_path() {
        let dir = std::env::temp_dir().join(format!("studio-mcp-decompose-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let state = AppState {
            core: core.clone(),
            comfy: comfy_routes::state_from_core(core.clone()),
            video: None,
            midi: Arc::new(midi_routes::MidiService::open_at(dir.clone()).unwrap()),
            storyboard: Arc::new(
                studio_core::storyboard_service::StoryboardService::open_at(dir.clone()).unwrap(),
            ),
            rig: Arc::new(rig_routes::RigService::open_at(dir.clone()).unwrap()),
            activity: Arc::new(studio_core::agent_activity::AgentActivityLog::new()),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
        };

        // 1. HTTP 腿严格拒绝任何非 null 的 imagePath（包括空串 / 数字 / 数组 / 对象）
        for bad_image_path in [
            json!("C:/Windows/win.ini"),
            json!(""),
            json!(123),
            json!(["/etc/passwd"]),
            json!({ "path": "a.png" }),
        ] {
            let blocked = call_tool(
                &state,
                "studio_rig_project",
                &json!({ "action": "decompose_image", "imagePath": bad_image_path }),
            )
            .await;
            assert!(
                blocked.is_err(),
                "expected imagePath={bad_image_path} to be rejected on HTTP leg"
            );
            assert!(blocked.err().unwrap().message.contains("HTTP 通道不读取本机路径"));
        }

        // 2. 用内置 16 层二次元演示角色渲染标准透明底 PNG 并写入作品图库
        let (demo_doc, _, _) = studio_rig::create_demo_rig("拆层测试源立绘", None).unwrap();
        let evaluated = studio_rig::eval::RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let demo_png =
            studio_rig::raster::render_frame_png(&demo_doc, &evaluated, 512, 640, None).unwrap();
        let receipt = core
            .import_gallery_image(Uuid::new_v4(), "拆层测试图库原图", "test", &demo_png)
            .unwrap();
        let job_id = receipt.job_id.to_string();
        let asset_id = receipt.artifacts[0].asset_id.clone();

        // 2b. targetMaxDim 显式越界（<256 或 >2048）必须严格报错 invalid_request，不静默 clamp
        for bad_dim in [128u32, 4096u32] {
            let bad = call_tool(
                &state,
                "studio_rig_project",
                &json!({
                    "action": "decompose_image",
                    "jobId": job_id,
                    "assetId": asset_id,
                    "mode": "local_fast",
                    "targetMaxDim": bad_dim
                }),
            )
            .await
            .err()
            .expect("targetMaxDim 越界必须被拒绝");
            assert_eq!(bad.code, "invalid_request");
        }

        // 3. 通过 MCP HTTP 腿从图库 { jobId, assetId } 一键拆层（local_fast）
        let fast_out = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "decompose_image",
                "name": "MCP 图库一键拆层",
                "jobId": job_id,
                "assetId": asset_id,
                "mode": "local_fast",
                "targetMaxDim": 512
            }),
        )
        .await
        .expect("decompose_image from gallery must succeed");
        let pid = fast_out.data["project"]["id"].as_str().unwrap().to_owned();
        assert_eq!(fast_out.data["project"]["name"], "MCP 图库一键拆层");
        assert!(
            fast_out.data["project"]["stats"]["layerCount"].as_u64().unwrap() >= 16,
            "单图拆层应产出 >=16 层，实际={}",
            fast_out.data["project"]["stats"]["layerCount"]
        );
        assert_eq!(fast_out.data["decomposeReport"]["mode"], "local_fast");
        assert_eq!(fast_out.data["decomposeReport"]["hadTransparentBg"], true);
        assert!(fast_out.data["decomposeReport"]["layerCount"].as_u64().unwrap() >= 16);
        assert!(fast_out.data["decomposeReport"]["cloudProfileUsed"].is_null());
        assert_eq!(fast_out.data["decomposeReport"]["cloudHits"], 0);
        assert_eq!(
            fast_out.data["decomposeReport"]["auxReports"].as_array().unwrap().len(),
            4
        );

        let proj_dir = dir.join("rigs").join(&pid);
        for expected_file in [
            "source.png",
            "source.psd",
            "model.soulrig",
            "meta.json",
            "decompose_report.json",
        ] {
            assert!(
                proj_dir.join(expected_file).is_file(),
                "工程目录缺少落盘文件 {expected_file}"
            );
        }

        // 4. hybrid_cloud 在无云端渠道时优雅降级并上报清晰中文 warning
        let hybrid_out = call_tool(
            &state,
            "studio_rig_project",
            &json!({
                "action": "decompose_image",
                "name": "MCP 端云降级测试",
                "jobId": job_id,
                "assetId": asset_id,
                "mode": "hybrid_cloud",
                "targetMaxDim": 512
            }),
        )
        .await
        .expect("hybrid_cloud without configured cloud profile should gracefully fall back");
        assert_eq!(hybrid_out.data["decomposeReport"]["mode"], "hybrid_cloud");
        assert!(hybrid_out.data["decomposeReport"]["cloudProfileUsed"].is_null());
        assert_eq!(hybrid_out.data["decomposeReport"]["cloudHits"], 0);
        let warnings = hybrid_out.data["decomposeReport"]["warnings"].as_array().unwrap();
        assert!(!warnings.is_empty(), "无云端渠道降级必须上报清晰中文 warning");
        assert!(
            warnings.iter().any(|w| w.as_str().is_some_and(|s| s.contains("回退"))),
            "warning 应包含清晰中文回退提示：{warnings:?}"
        );
        assert_eq!(
            core.gallery_recent(32, None).unwrap().items.len(),
            1,
            "拆层流程不得向作品图库追加中间图像"
        );

        drop(state);
        drop(core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
