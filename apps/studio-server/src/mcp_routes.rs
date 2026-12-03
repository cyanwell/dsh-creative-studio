//! MCP · HTTP 腿（Streamable HTTP 的最小子集：POST /mcp，响应 application/json）。
//!
//! ★ 为什么 Core 自己也说 MCP：
//!   stdio 腿（adapters/mcp/stdio.mjs）要求宿主能 spawn 子进程。网页版、远程、沙箱宿主不能，
//!   它们只认 HTTP。和 agent-soul v4 一样的判据：「换一个宿主，改动量应该是填一个地址」。
//!
//! ★ 边界与 `/api/v1/agent/*` 完全相同（挂在同一个 authorize_agent 守卫下：拒 Origin、只认回环 Host 与对端）：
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
                    let pid = required(args, "projectId")?;
                    let attach = video_routes::AttachGalleryClipRequest {
                        job_id: required(args, "jobId")?.to_owned(),
                        asset_id: required(args, "assetId")?.to_owned(),
                        duration_ms: args.get("durationMs").and_then(Value::as_u64),
                        ken_burns: args.get("kenBurns").cloned().and_then(|v| serde_json::from_value(v).ok()),
                    };
                    let project = video_routes::attach_gallery_clip_inner(video, pid, attach, Uuid::new_v4())
                        .await
                        .map_err(ToolError::from)?;
                    Ok(ToolOutput::data(serde_json::to_value(project).unwrap_or(Value::Null)))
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
                    if matches!(k.as_str(), "html" | "rawHtml" | "jpegBase64" | "base64")
                        && v.as_str().is_some_and(|s| s.len() > 200)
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
                Ok(tool_result(call_tool(state, &name, &args).await))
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
                "studio_prompt_compile"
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
}
