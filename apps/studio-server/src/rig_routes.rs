use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use studio_api::{
    ApiError, ApiErrorCode, CompatEditFormat, ErrorEnvelope, ImageEditMetadata, ImageEditRequest,
    ImageInput, KenBurnsMotion, OutputFormat, ProfileSummary, SuccessEnvelope,
};
use studio_core::{
    StudioCore,
    agent_activity::AgentActivityLog,
    video_service::{VideoProject, VideoService, VideoServiceError},
};
use studio_rig::autorig::{AutoRigOptions, LayerSemanticOverride, auto_rig_from_layers};
use studio_rig::behavior::BehaviorEngine;
use studio_rig::container::{read_soulrig_file, write_soulrig_bytes};
use studio_rig::decompose::{
    AuxiliaryAlignReport, CloudInpaintSet, DecomposeMode, DecomposeOptions, MIN_CLOUD_ALIGN_NCC,
    build_cloud_inpaint_prompts, build_industrial_v3_plate_prompts, decompose_image_with_inpaint,
    prepare_industrial_master_png, prepare_standardized_source,
};
use studio_rig::eval::RigRuntime;
use studio_rig::ir::{
    AmbientLightConfig, BodySide, PARAM_EYE_L_OPEN, PARAM_EYE_R_OPEN, SemanticPart,
    SoulRigDocument,
};
use studio_rig::motion::{MotionClip, MotionPlayer, builtin_motion_clips, find_builtin_motion};
use studio_rig::multiview::{TurnaroundBuildOptions, decompose_turnaround_v5, encode_rgba_png};
use studio_rig::physics::PhysicsSolver;
use studio_rig::plugins::{
    ExportPluginOutcome, PluginReloadReport, RigPluginHost, RigPluginKind, RigPluginManifest,
    ensure_builtin_sample_plugins, is_allowed_python_filename, is_valid_decomposer_cloud_slot,
    run_loaded_exporter,
};
use studio_rig::psd::{
    PsdDocument, PsdLayer, generate_demo_character_psd, pack_industrial_layers_dir_to_psd,
    psd_key_from_blend_mode, read_psd, write_psd,
};
use studio_rig::raster::{
    CpuRasterizer, MotionPreset, PremulTexture, export_preview_gif, render_frame_png,
    render_motion_gif, render_motion_reel_gif, sample_motion_preset_params,
};
use studio_rig::{RigError, import_psd_and_auto_rig};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::midi_routes::{Base64DecodeError, base64_decode_bounded, base64_encode};

pub(crate) const MAX_IMPORT_PSD_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_DECOMPOSE_IMAGE_BYTES: usize = 24 * 1024 * 1024;
const MAX_RIG_DEFAULT_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_RIG_LARGE_UPLOAD_HTTP_BODY_BYTES: usize = 48 * 1024 * 1024;
const CLOUD_INPAINT_SLOT_TIMEOUT_SECS: u64 = 75;
const INDUSTRIAL_V3_PLATE_TIMEOUT_SECS: u64 = 180;
const INDUSTRIAL_V3_PYTHON_TIMEOUT_SECS: u64 = 600;
const INDUSTRIAL_V3_MAX_CONCURRENT_PLATES: usize = 3;
const INDUSTRIAL_V3_MAX_PIPE_BYTES: usize = 128 * 1024;
/// 重 CPU 操作（import-psd / decompose-image / auto-rig / render-frame / export-gif / push-to-video）的并发许可上限。
const MAX_CONCURRENT_HEAVY_RIG_JOBS: usize = 3;

// ============================================================================
// 错误模型与安全校验工具
// ============================================================================

#[derive(Debug)]
pub(crate) struct HttpApiError {
    status: StatusCode,
    request_id: Uuid,
    pub(crate) error: ApiError,
}

impl HttpApiError {
    pub(crate) fn new(
        status: StatusCode,
        request_id: Uuid,
        code: ApiErrorCode,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self {
            status,
            request_id,
            error: ApiError {
                code,
                message: message.into(),
                retryable,
            },
        }
    }
}

impl IntoResponse for HttpApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorEnvelope {
                request_id: self.request_id,
                error: self.error,
            }),
        )
            .into_response()
    }
}

#[derive(Debug)]
pub enum RigServiceError {
    NotFound(String),
    InvalidRequest(String),
    PayloadTooLarge(String),
    ServiceBusy(String),
    Timeout(String),
    Internal(String),
}

impl std::fmt::Display for RigServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m)
            | Self::InvalidRequest(m)
            | Self::PayloadTooLarge(m)
            | Self::ServiceBusy(m)
            | Self::Timeout(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RigServiceError {}

impl From<std::io::Error> for RigServiceError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(format!("SoulRig 存储 I/O 失败：{err}"))
    }
}

impl From<RigError> for RigServiceError {
    fn from(err: RigError) -> Self {
        match err {
            RigError::Psd(msg) => Self::InvalidRequest(format!("PSD 解析/导出失败：{msg}")),
            RigError::AutoRig(msg) => Self::InvalidRequest(format!("自动绑定失败：{msg}")),
            RigError::Container(msg) => Self::Internal(format!("SoulRig 容器读写失败：{msg}")),
            RigError::Image(msg) => Self::Internal(format!("图像编解码失败：{msg}")),
            RigError::Render(msg) => Self::InvalidRequest(format!("渲染失败：{msg}")),
            RigError::PluginTimeout(secs) => {
                Self::Timeout(format!("外部导出插件执行超时（上限 {secs} 秒）"))
            }
            RigError::Plugin(msg) => {
                if msg.contains("not found") {
                    Self::NotFound(format!("插件不存在：{msg}"))
                } else {
                    Self::InvalidRequest(format!("插件执行失败：{msg}"))
                }
            }
            RigError::Io(e) => Self::Internal(format!("SoulRig 文件读写错误：{e}")),
        }
    }
}

pub(crate) fn map_rig_error(err: RigServiceError, id: Uuid) -> HttpApiError {
    match err {
        RigServiceError::NotFound(msg) => {
            HttpApiError::new(StatusCode::NOT_FOUND, id, ApiErrorCode::JobNotFound, msg, false)
        }
        RigServiceError::InvalidRequest(msg) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        ),
        RigServiceError::PayloadTooLarge(msg) => HttpApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        ),
        RigServiceError::ServiceBusy(msg) => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::ServiceUnavailable,
            msg,
            true,
        ),
        RigServiceError::Timeout(msg) => HttpApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            id,
            ApiErrorCode::UpstreamError,
            msg,
            true,
        ),
        RigServiceError::Internal(msg) => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            msg,
            false,
        ),
    }
}

fn map_video_error(err: VideoServiceError, id: Uuid) -> HttpApiError {
    match err {
        VideoServiceError::ProjectNotFound
        | VideoServiceError::MediaNotFound
        | VideoServiceError::AssetNotFound
        | VideoServiceError::ExportJobNotFound => HttpApiError::new(
            StatusCode::NOT_FOUND,
            id,
            ApiErrorCode::JobNotFound,
            "目标视频工程不存在",
            false,
        ),
        VideoServiceError::InvalidRequest(msg) => HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        ),
        VideoServiceError::InvalidMedia | VideoServiceError::IdempotencyConflict => {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "推送至视频工程的媒体资源无效",
                false,
            )
        }
        VideoServiceError::ToolUnavailable => HttpApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            id,
            ApiErrorCode::UnsupportedCapability,
            "视频工具 FFmpeg 不可用",
            true,
        ),
        _ => HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "推送到视频工程时发生内部错误",
            false,
        ),
    }
}

/// 检查是否为 Windows 保留设备名（按首个 `.` 拆出 stem，大小写不敏感）。
fn is_windows_reserved_device_name(raw: &str) -> bool {
    let stem = raw.split('.').next().unwrap_or(raw).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 严格标识符安全校验：仅允许 1..=128 字符 `[A-Za-z0-9._-]`，严禁 `.`、`..`、`/`、`\`、控制字符及 Windows 保留设备名。
pub(crate) fn validate_identifier(raw: &str, field: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 128
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains("..")
        && !is_windows_reserved_device_name(trimmed)
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(format!(
            "{field} 不合法：仅允许 1-128 字符的 [A-Za-z0-9._-]，且严禁 '.'、'..'、路径分隔符与 Windows 保留设备名"
        ));
    }
    Ok(trimmed.to_owned())
}

/// 严格工程 ID 安全校验：在 `validate_identifier` 基础上额外封禁保留目录名
/// （`plugins`、`_industrial_jobs` 及所有以下划线 `_` 开头的内部目录名）。
pub(crate) fn validate_project_id(raw: &str) -> Result<String, String> {
    let safe = validate_identifier(raw, "projectId")?;
    if safe.eq_ignore_ascii_case("plugins")
        || safe.eq_ignore_ascii_case("_industrial_jobs")
        || safe.starts_with('_')
    {
        return Err(format!(
            "projectId '{safe}' 为系统保留目录名，不允许作为 SoulRig 工程 ID"
        ));
    }
    Ok(safe)
}

/// 严格导出文件名校验：禁止路径分隔符、`..`、控制字符、非法字符与 Windows 保留设备名，确保落盘路径永远留在 `exports/` 目录内。
pub(crate) fn validate_export_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let invalid = trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || is_windows_reserved_device_name(trimmed)
        || trimmed.bytes().any(|b| {
            matches!(
                b,
                b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|' | 0x00..=0x1f | 0x7f
            )
        });
    if invalid {
        return Err(
            "fileName 不合法：仅允许单层安全文件名（1-128 字符），严禁路径分隔符、'..' 与 Windows 保留设备名"
                .to_owned(),
        );
    }
    let path = Path::new(trimmed);
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(trimmed.to_owned()),
        _ => Err("fileName 必须是单个文件名，不能包含目录层级".to_owned()),
    }
}

/// 校验目标路径不是已存在的符号链接，防止符号链接覆写攻击。
fn reject_existing_symlink(path: &Path) -> Result<(), RigServiceError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RigServiceError::InvalidRequest(format!(
                    "拒绝操作符号链接目标路径：{}",
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("<unknown>")
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RigServiceError::from(err)),
    }
}

/// 在规范化后的 `exports_dir` 内安全解析单个导出目标路径，严防符号链接覆盖与越界写盘。
fn resolve_safe_export_target(
    exports_dir: &Path,
    file_name: &str,
) -> Result<(String, PathBuf), RigServiceError> {
    let safe_name = validate_export_filename(file_name).map_err(RigServiceError::InvalidRequest)?;
    reject_existing_symlink(exports_dir)?;
    fs::create_dir_all(exports_dir)?;
    let canon_exports = fs::canonicalize(exports_dir)?;
    let target = canon_exports.join(&safe_name);
    if target.parent() != Some(canon_exports.as_path()) {
        return Err(RigServiceError::InvalidRequest(
            "导出文件路径越界：必须位于工程 exports 目录内".to_owned(),
        ));
    }
    reject_existing_symlink(&target)?;
    if target.exists() {
        let canon_target = fs::canonicalize(&target)?;
        if !canon_target.starts_with(&canon_exports) {
            return Err(RigServiceError::InvalidRequest(
                "导出文件路径逃逸工程 exports 目录边界".to_owned(),
            ));
        }
    }
    Ok((safe_name, target))
}

fn sanitize_project_name(raw: Option<&str>, fallback: &str) -> Result<String, RigServiceError> {
    match raw {
        None => Ok(fallback.to_owned()),
        Some(text) => {
            let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
            let trimmed = cleaned.trim();
            if trimmed.is_empty() {
                return Ok(fallback.to_owned());
            }
            if trimmed.chars().count() > 120 {
                return Err(RigServiceError::InvalidRequest(
                    "工程名称不能超过 120 字".to_owned(),
                ));
            }
            Ok(trimmed.to_owned())
        }
    }
}

/// 零依赖标准 IEEE 802.3 CRC32 计算（与 `crc32fast` 逐比特一致）。
pub(crate) fn compute_crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// 零依赖 UTC RFC3339 时间戳格式化（Howard Hinnant 算法）。
fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), RigServiceError> {
    reject_existing_symlink(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp.{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or("bin"),
        Uuid::new_v4().simple()
    ));
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            reject_existing_symlink(path)?;
            let write_res = fs::write(path, bytes);
            let _ = fs::remove_file(&tmp);
            write_res.map_err(RigServiceError::from)
        }
    }
}

/// 严格按文件头魔数嗅探单图拆层输入格式：仅允许 PNG / JPEG / WebP（拒绝 GIF、SVG 及任意文件）。
pub(crate) fn sniff_decompose_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        Some("image/png")
    } else if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// 复用 studio-core 权威脱敏引擎清洗云端错误信息，并做空白折叠与 UTF-8 字符边界安全的 180 字符截断，
/// 防止任何上游回显的密钥/令牌/URL 凭据进入 warning 或日志。
fn sanitize_cloud_warning_text(raw: &str) -> String {
    let redacted = studio_core::redact::redact(raw);
    let mut collapsed = String::with_capacity(redacted.len().min(200));
    let mut char_count = 0usize;
    for tok in redacted.split_whitespace() {
        if !collapsed.is_empty() {
            if char_count + 1 >= 180 {
                break;
            }
            collapsed.push(' ');
            char_count += 1;
        }
        for ch in tok.chars() {
            if char_count >= 180 {
                break;
            }
            collapsed.push(ch);
            char_count += 1;
        }
        if char_count >= 180 {
            break;
        }
    }
    if collapsed.is_empty() {
        "上游服务未返回详细原因".to_owned()
    } else {
        collapsed
    }
}

// ============================================================================
// 语义与左右侧双向映射工具
// ============================================================================

fn semantic_part_to_str(part: SemanticPart) -> String {
    if let SemanticPart::HandGestureSlot { side, slot_index } = part {
        let side_slug = match side {
            BodySide::Left => "left",
            BodySide::Right => "right",
            BodySide::Center => "center",
        };
        return format!("hand_gesture_slot_{side_slug}_{slot_index}");
    }
    serde_json::to_value(part)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn semantic_part_side(part: SemanticPart) -> &'static str {
    match part {
        SemanticPart::HairBackLeft
        | SemanticPart::HairFrontLeft
        | SemanticPart::HairSideLeft
        | SemanticPart::HairSideInnerLeft
        | SemanticPart::HairSideOuterLeft
        | SemanticPart::EarLeft
        | SemanticPart::EyebrowLeft
        | SemanticPart::EyeWhiteLeft
        | SemanticPart::EyeScleraShadowLeft
        | SemanticPart::EyeIrisLeft
        | SemanticPart::EyePupilLeft
        | SemanticPart::EyeHighlightLeft
        | SemanticPart::EyeLashLeft
        | SemanticPart::EyeLashLowerLeft
        | SemanticPart::EyelidSkinUpperLeft
        | SemanticPart::EyelidSkinLowerLeft
        | SemanticPart::EyelidCreaseLeft
        | SemanticPart::ShoulderCapLeft
        | SemanticPart::ArmUpperLeft
        | SemanticPart::ArmForearmLeft
        | SemanticPart::SleeveCuffLeft
        | SemanticPart::ArmWristLeft
        | SemanticPart::HandLeft
        | SemanticPart::HandGestureSlot {
            side: BodySide::Left,
            ..
        } => "left",
        SemanticPart::HairBackRight
        | SemanticPart::HairFrontRight
        | SemanticPart::HairSideRight
        | SemanticPart::HairSideInnerRight
        | SemanticPart::HairSideOuterRight
        | SemanticPart::EarRight
        | SemanticPart::EyebrowRight
        | SemanticPart::EyeWhiteRight
        | SemanticPart::EyeScleraShadowRight
        | SemanticPart::EyeIrisRight
        | SemanticPart::EyePupilRight
        | SemanticPart::EyeHighlightRight
        | SemanticPart::EyeLashRight
        | SemanticPart::EyeLashLowerRight
        | SemanticPart::EyelidSkinUpperRight
        | SemanticPart::EyelidSkinLowerRight
        | SemanticPart::EyelidCreaseRight
        | SemanticPart::ShoulderCapRight
        | SemanticPart::ArmUpperRight
        | SemanticPart::ArmForearmRight
        | SemanticPart::SleeveCuffRight
        | SemanticPart::ArmWristRight
        | SemanticPart::HandRight
        | SemanticPart::HandGestureSlot {
            side: BodySide::Right,
            ..
        } => "right",
        _ => "center",
    }
}

fn parse_body_side(side: &str) -> Result<BodySide, RigServiceError> {
    let norm = side.trim().to_ascii_lowercase();
    match norm.as_str() {
        "left" | "l" => Ok(BodySide::Left),
        "right" | "r" => Ok(BodySide::Right),
        "center" | "none" | "both" | "" => Ok(BodySide::Center),
        other => Err(RigServiceError::InvalidRequest(format!(
            "不支持的 side 值 '{other}'（允许 left / right / center / none）"
        ))),
    }
}

fn parse_semantic_part(raw: &str) -> Result<SemanticPart, RigServiceError> {
    let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
    if let Some(rest) = norm.strip_prefix("hand_gesture_slot_") {
        let mut parts = rest.split('_');
        if let (Some(side_tok), Some(slot_tok), None) = (parts.next(), parts.next(), parts.next()) {
            if let Ok(slot_index) = slot_tok.parse::<u8>() {
                if slot_index <= 5 {
                    let side = parse_body_side(side_tok)?;
                    return Ok(SemanticPart::HandGestureSlot { side, slot_index });
                }
            }
        }
    }
    serde_json::from_value::<SemanticPart>(serde_json::Value::String(norm)).map_err(|_| {
        RigServiceError::InvalidRequest(format!(
            "不支持的图层语义 '{raw}'（请使用如 face / hair_front / hair_back / eye_white_left / eye_iris_left / mouth_interior / arm_upper_left / arm_forearm_left / arm_wrist_left / hand_left / hand_gesture_slot_left_0 / skirt 等标准 snake_case 语义）"
        ))
    })
}

fn select_parent_deformer_for_semantic(sem: SemanticPart) -> &'static str {
    match sem {
        SemanticPart::Body
        | SemanticPart::ShoulderCap
        | SemanticPart::ArmUpper
        | SemanticPart::ArmForearm
        | SemanticPart::SleeveCuff
        | SemanticPart::ArmWrist
        | SemanticPart::Hand
        | SemanticPart::HandGestureSlot {
            side: BodySide::Center,
            ..
        } => "def_body_breath",
        SemanticPart::Neck | SemanticPart::NeckShadow => "def_neck_follow",
        SemanticPart::ShoulderCapLeft | SemanticPart::ArmUpperLeft => "deformer_arm_l_shoulder",
        SemanticPart::ArmForearmLeft | SemanticPart::SleeveCuffLeft => "deformer_arm_l_elbow",
        SemanticPart::ArmWristLeft
        | SemanticPart::HandLeft
        | SemanticPart::HandGestureSlot {
            side: BodySide::Left,
            ..
        } => "deformer_arm_l_wrist",
        SemanticPart::ShoulderCapRight | SemanticPart::ArmUpperRight => "deformer_arm_r_shoulder",
        SemanticPart::ArmForearmRight | SemanticPart::SleeveCuffRight => "deformer_arm_r_elbow",
        SemanticPart::ArmWristRight
        | SemanticPart::HandRight
        | SemanticPart::HandGestureSlot {
            side: BodySide::Right,
            ..
        } => "deformer_arm_r_wrist",
        SemanticPart::Skirt => "deformer_skirt_sway",
        SemanticPart::SkirtRuffleOuter => "deformer_skirt_ruffle_outer",
        SemanticPart::SkirtRuffleMid => "deformer_skirt_ruffle_mid",
        SemanticPart::SkirtRuffleInner => "deformer_skirt_ruffle_inner",
        SemanticPart::TailRoot => "def_tail_root",
        SemanticPart::TailMid => "def_tail_mid",
        SemanticPart::TailTip => "def_tail_tip",
        SemanticPart::CatEarLeft
        | SemanticPart::CatEarBackLeft
        | SemanticPart::CatEarTuftLeft => "def_cat_ear_l",
        SemanticPart::CatEarRight
        | SemanticPart::CatEarBackRight
        | SemanticPart::CatEarTuftRight => "def_cat_ear_r",
        SemanticPart::Face
        | SemanticPart::Ear
        | SemanticPart::EarLeft
        | SemanticPart::EarRight
        | SemanticPart::Nose
        | SemanticPart::Blush => "def_face_nine_pose",
        SemanticPart::EyeWhite
        | SemanticPart::EyeWhiteLeft
        | SemanticPart::EyeWhiteRight
        | SemanticPart::EyeScleraShadow
        | SemanticPart::EyeScleraShadowLeft
        | SemanticPart::EyeScleraShadowRight
        | SemanticPart::EyeLash
        | SemanticPart::EyeLashLeft
        | SemanticPart::EyeLashRight
        | SemanticPart::EyeLashLower
        | SemanticPart::EyeLashLowerLeft
        | SemanticPart::EyeLashLowerRight
        | SemanticPart::EyelidSkinUpper
        | SemanticPart::EyelidSkinUpperLeft
        | SemanticPart::EyelidSkinUpperRight
        | SemanticPart::EyelidSkinLower
        | SemanticPart::EyelidSkinLowerLeft
        | SemanticPart::EyelidSkinLowerRight
        | SemanticPart::EyelidCrease
        | SemanticPart::EyelidCreaseLeft
        | SemanticPart::EyelidCreaseRight => "def_eyes_root",
        SemanticPart::EyeIris
        | SemanticPart::EyeIrisLeft
        | SemanticPart::EyeIrisRight
        | SemanticPart::EyePupil
        | SemanticPart::EyePupilLeft
        | SemanticPart::EyePupilRight
        | SemanticPart::EyeHighlight
        | SemanticPart::EyeHighlightLeft
        | SemanticPart::EyeHighlightRight => "def_eye_gaze",
        SemanticPart::MouthInterior
        | SemanticPart::MouthUpperSkin
        | SemanticPart::MouthLowerSkin
        | SemanticPart::Teeth
        | SemanticPart::TeethUpper
        | SemanticPart::TeethLower
        | SemanticPart::Tongue
        | SemanticPart::MouthLip => "def_mouth_group",
        SemanticPart::Eyebrow | SemanticPart::EyebrowLeft | SemanticPart::EyebrowRight => {
            "def_brows_group"
        }
        SemanticPart::HairFront
        | SemanticPart::HairFrontCenter
        | SemanticPart::HairFrontLeft
        | SemanticPart::HairFrontRight
        | SemanticPart::Ahoge
        | SemanticPart::HairShadow => "def_hair_front",
        SemanticPart::HairSide
        | SemanticPart::HairSideLeft
        | SemanticPart::HairSideRight
        | SemanticPart::HairSideInner
        | SemanticPart::HairSideInnerLeft
        | SemanticPart::HairSideInnerRight
        | SemanticPart::HairSideOuter
        | SemanticPart::HairSideOuterLeft
        | SemanticPart::HairSideOuterRight => "def_hair_side",
        SemanticPart::HairBack
        | SemanticPart::HairBackLeft
        | SemanticPart::HairBackCenter
        | SemanticPart::HairBackRight => "def_hair_back",
        SemanticPart::Accessory | SemanticPart::AccessoryChain => "def_accessory",
        SemanticPart::Unknown => "def_head_container",
    }
}

fn select_render_group_for_semantic(sem: SemanticPart) -> &'static str {
    match sem {
        SemanticPart::HairBack
        | SemanticPart::HairBackLeft
        | SemanticPart::HairBackCenter
        | SemanticPart::HairBackRight
        | SemanticPart::CatEarBackLeft
        | SemanticPart::CatEarBackRight => "rg_hair_back",
        SemanticPart::Body
        | SemanticPart::Neck
        | SemanticPart::NeckShadow
        | SemanticPart::ShoulderCap
        | SemanticPart::ShoulderCapLeft
        | SemanticPart::ShoulderCapRight
        | SemanticPart::ArmUpper
        | SemanticPart::ArmUpperLeft
        | SemanticPart::ArmUpperRight
        | SemanticPart::ArmForearm
        | SemanticPart::ArmForearmLeft
        | SemanticPart::ArmForearmRight
        | SemanticPart::SleeveCuff
        | SemanticPart::SleeveCuffLeft
        | SemanticPart::SleeveCuffRight
        | SemanticPart::ArmWrist
        | SemanticPart::ArmWristLeft
        | SemanticPart::ArmWristRight
        | SemanticPart::Hand
        | SemanticPart::HandLeft
        | SemanticPart::HandRight
        | SemanticPart::HandGestureSlot { .. }
        | SemanticPart::Skirt
        | SemanticPart::SkirtRuffleOuter
        | SemanticPart::SkirtRuffleMid
        | SemanticPart::SkirtRuffleInner
        | SemanticPart::TailRoot
        | SemanticPart::TailMid
        | SemanticPart::TailTip => "rg_body",
        SemanticPart::HairFront
        | SemanticPart::HairFrontCenter
        | SemanticPart::HairFrontLeft
        | SemanticPart::HairFrontRight
        | SemanticPart::Ahoge
        | SemanticPart::HairShadow
        | SemanticPart::HairSide
        | SemanticPart::HairSideLeft
        | SemanticPart::HairSideRight
        | SemanticPart::HairSideInner
        | SemanticPart::HairSideInnerLeft
        | SemanticPart::HairSideInnerRight
        | SemanticPart::HairSideOuter
        | SemanticPart::HairSideOuterLeft
        | SemanticPart::HairSideOuterRight
        | SemanticPart::Accessory
        | SemanticPart::AccessoryChain => "rg_hair_front",
        _ => "rg_head",
    }
}

pub(crate) fn parse_ambient_light_preset(
    raw: Option<&str>,
) -> Result<(AmbientLightConfig, &'static str), RigServiceError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((AmbientLightConfig::default(), "natural"));
    };
    let norm = s.to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "natural" | "default" | "none" => Ok((AmbientLightConfig::default(), "natural")),
        "moonlight" | "starry_moon" | "starlight" => Ok((
            AmbientLightConfig {
                multiply: [0.88, 0.92, 1.06],
                screen: [0.02, 0.04, 0.09],
                bottom_fade_start: 0.86,
                bottom_fade_end: 1.0,
                rim_color: [0.58, 0.78, 1.0, 0.30],
            },
            "moonlight",
        )),
        "cyan_morning" | "morning" | "azure_morning" => Ok((
            AmbientLightConfig {
                multiply: [0.96, 1.02, 1.04],
                screen: [0.04, 0.08, 0.07],
                bottom_fade_start: 0.90,
                bottom_fade_end: 1.0,
                rim_color: [0.52, 0.90, 0.86, 0.24],
            },
            "cyan_morning",
        )),
        "obsidian_cool" | "obsidian" | "cool" => Ok((
            AmbientLightConfig {
                multiply: [0.82, 0.86, 0.96],
                screen: [0.01, 0.03, 0.06],
                bottom_fade_start: 0.84,
                bottom_fade_end: 1.0,
                rim_color: [0.46, 0.68, 0.98, 0.36],
            },
            "obsidian_cool",
        )),
        other => Err(RigServiceError::InvalidRequest(format!(
            "不支持的环境光预设 '{other}'（允许 natural / moonlight / cyan_morning / obsidian_cool）"
        ))),
    }
}

pub(crate) fn parse_motion_preset(
    raw: Option<&str>,
) -> Result<(MotionPreset, &'static str), RigServiceError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((MotionPreset::Showcase, "showcase"));
    };
    let norm = s.to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "showcase" => Ok((MotionPreset::Showcase, "showcase")),
        "head_turn" | "headturn" => Ok((MotionPreset::HeadTurn, "head_turn")),
        "blink_smile" | "blinksmile" => Ok((MotionPreset::BlinkSmile, "blink_smile")),
        "talk_lip_sync" | "talklipsync" | "lipsync" => {
            Ok((MotionPreset::TalkLipSync, "talk_lip_sync"))
        }
        "idle_breath" | "idlebreath" | "breath" => Ok((MotionPreset::IdleBreath, "idle_breath")),
        other => Err(RigServiceError::InvalidRequest(format!(
            "不支持的动作预设 '{other}'（允许 showcase / head_turn / blink_smile / talk_lip_sync / idle_breath）"
        ))),
    }
}

// ============================================================================
// 请求与响应 DTO（统一 camelCase）
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectSummary {
    pub id: String,
    pub name: String,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub layer_count: usize,
    pub mesh_count: usize,
    pub deformer_count: usize,
    pub physics_count: usize,
    pub preset_id: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigLayerDetail {
    pub id: String,
    pub name: String,
    pub semantic: String,
    pub side: String,
    pub visible: bool,
    pub opacity: f32,
    pub draw_order: i32,
    pub clipping: bool,
    pub mask_meshes: Vec<String>,
    pub invert_mask: bool,
    pub vertex_count: usize,
    pub triangle_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigParameterDetail {
    pub id: String,
    pub name: String,
    pub min: f32,
    pub default: f32,
    pub max: f32,
    pub value: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPhysicsGroupDetail {
    pub id: String,
    pub name: String,
    pub stiffness: f32,
    pub damping: f32,
    pub wind: f32,
    pub gravity: f32,
    pub pendulum_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigExpressionDetail {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectStats {
    pub layer_count: usize,
    pub mesh_count: usize,
    pub deformer_count: usize,
    pub physics_count: usize,
    pub vertex_count: usize,
    pub triangle_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectDetail {
    pub id: String,
    pub name: String,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub preset_id: Option<String>,
    pub updated_at: String,
    pub layers: Vec<RigLayerDetail>,
    pub parameters: Vec<RigParameterDetail>,
    pub physics_groups: Vec<RigPhysicsGroupDetail>,
    pub expressions: Vec<RigExpressionDetail>,
    pub stats: RigProjectStats,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectListResponse {
    pub projects: Vec<RigProjectSummary>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigProjectDetailResponse {
    pub project: RigProjectDetail,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigDeleteResponse {
    pub deleted: bool,
    pub id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDemoRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub preset_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPsdRequest {
    #[serde(default)]
    pub name: Option<String>,
    pub psd_base64: String,
    #[serde(default)]
    pub preset_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeImageRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub image_base64: Option<String>,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub asset_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub target_max_dim: Option<u32>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub decomposer_plugin_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuxiliaryAlignReportDto {
    pub slot: String,
    pub source: String,
    pub dx: f32,
    pub dy: f32,
    pub scale: f32,
    pub ncc_score: f32,
    pub note: String,
}

impl From<AuxiliaryAlignReport> for AuxiliaryAlignReportDto {
    fn from(r: AuxiliaryAlignReport) -> Self {
        Self {
            slot: r.slot,
            source: r.source,
            dx: r.dx,
            dy: r.dy,
            scale: r.scale,
            ncc_score: r.ncc_score,
            note: r.note,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeReportDto {
    pub mode: String,
    pub width: u32,
    pub height: u32,
    pub had_transparent_bg: bool,
    pub layer_count: usize,
    pub cloud_profile_used: Option<String>,
    pub cloud_model_used: Option<String>,
    pub cloud_hits: usize,
    pub cloud_fallbacks: usize,
    pub aux_reports: Vec<AuxiliaryAlignReportDto>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecomposeImageResponse {
    pub project: RigProjectDetail,
    pub decompose_report: DecomposeReportDto,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LayerOverrideInput {
    #[serde(default)]
    pub semantic: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub visible: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoRigRequest {
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub overrides: HashMap<String, LayerOverrideInput>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLayerRequest {
    #[serde(default)]
    pub semantic: Option<String>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default)]
    pub opacity: Option<f32>,
    #[serde(default)]
    pub draw_order: Option<i32>,
    #[serde(default)]
    pub mask_meshes: Option<Vec<String>>,
    #[serde(default)]
    pub invert_mask: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateParametersRequest {
    pub values: HashMap<String, f32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ScalarOrVec2 {
    Scalar(f32),
    Vec2([f32; 2]),
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePhysicsRequest {
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub stiffness: Option<f32>,
    #[serde(default)]
    pub damping: Option<f32>,
    #[serde(default)]
    pub wind: Option<ScalarOrVec2>,
    #[serde(default)]
    pub gravity: Option<ScalarOrVec2>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportGifRequest {
    #[serde(default)]
    pub motion: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub frames: Option<usize>,
    #[serde(default)]
    pub save_to_gallery: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSoulrigResponse {
    pub file_name: String,
    pub saved_path: String,
    pub byte_len: u64,
    pub crc32_hex: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPsdResponse {
    pub file_name: String,
    pub saved_path: String,
    pub byte_len: u64,
    pub layer_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportGifResponse {
    pub file_name: String,
    pub saved_path: String,
    pub byte_len: u64,
    pub width: u32,
    pub height: u32,
    pub frames: usize,
    pub fps: u32,
    pub motion: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_note: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderFrameRequest {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub params: Option<HashMap<String, f32>>,
    #[serde(default)]
    pub transparent: Option<bool>,
    #[serde(default)]
    pub ambient_preset: Option<String>,
}

const MAX_MOTION_REEL_CLIPS: usize = 6;
const MAX_INLINE_MOTION_GIF_BYTES: usize = 8_000_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionClipSummaryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub duration_sec: f32,
    pub looping: bool,
    pub category: String,
    pub track_count: usize,
    pub driven_params: Vec<String>,
}

impl From<&MotionClip> for MotionClipSummaryDto {
    fn from(clip: &MotionClip) -> Self {
        Self {
            id: clip.id.clone(),
            name: clip.name.clone(),
            description: clip.description.clone(),
            duration_sec: clip.duration_sec,
            looping: clip.looping,
            category: clip.category.clone(),
            track_count: clip.tracks.len(),
            driven_params: clip.tracks.iter().map(|t| t.param_id.clone()).collect(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigMotionListResponse {
    pub motions: Vec<MotionClipSummaryDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderMotionGifRequest {
    #[serde(default)]
    pub motion_id: Option<String>,
    /// 兼容调用方同时传 `motion` 与 `motionId`（如插件或脚本客户端）
    #[serde(default)]
    pub motion: Option<String>,
    #[serde(default)]
    pub motion_ids: Option<Vec<String>>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub save_to_gallery: Option<bool>,
    #[serde(default)]
    pub include_base64: Option<bool>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub ambient_preset: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderMotionGifResponse {
    pub file_name: String,
    pub saved_path: String,
    pub byte_len: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub motion_ids: Vec<String>,
    pub duration_sec: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gif_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gif_base64_omitted: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushToVideoRequest {
    #[serde(default)]
    pub video_project_id: Option<String>,
    #[serde(default)]
    pub motion: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub frames: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushToVideoResponse {
    pub attached: bool,
    pub file_name: String,
    pub saved_path: String,
    pub byte_len: u64,
    pub frame_saved_path: String,
    pub width: u32,
    pub height: u32,
    pub frames: usize,
    pub fps: u32,
    pub motion: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_video_project: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_project: Option<VideoProject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginDto {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: RigPluginKind,
    pub enabled: bool,
    pub description: String,
    pub config: serde_json::Value,
    pub has_command: bool,
}

impl From<RigPluginManifest> for RigPluginDto {
    fn from(m: RigPluginManifest) -> Self {
        Self {
            id: m.id,
            name: m.name,
            version: m.version,
            kind: m.kind,
            enabled: m.enabled,
            description: m.description,
            config: m.config,
            has_command: m.command.is_some(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginReloadReportDto {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    pub errors: Vec<String>,
    pub total_loaded: usize,
}

impl From<PluginReloadReport> for RigPluginReloadReportDto {
    fn from(r: PluginReloadReport) -> Self {
        Self {
            added: r.added,
            updated: r.updated,
            removed: r.removed,
            errors: r.errors,
            total_loaded: r.total_loaded,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginListResponse {
    pub plugins_dir: String,
    pub plugins: Vec<RigPluginDto>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RigPluginReloadResponse {
    pub report: RigPluginReloadReportDto,
    pub plugins: Vec<RigPluginDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TogglePluginRequest {
    pub enabled: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TogglePluginResponse {
    pub plugin: RigPluginDto,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunExporterPluginRequest {
    #[serde(default)]
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPluginOutcomeDto {
    pub plugin_id: String,
    pub mode: String,
    pub file_name: String,
    pub output_path: String,
    pub bytes_written: u64,
    pub stdout_tail: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunExporterPluginResponse {
    pub outcome: ExportPluginOutcomeDto,
}

// ============================================================================
// SoulRigDocument -> Summary / Detail 投影工具
// ============================================================================

fn extract_preset_id(doc: &SoulRigDocument) -> Option<String> {
    doc.metadata
        .get("applied_rig_preset")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn current_param_values(doc: &SoulRigDocument) -> HashMap<String, f32> {
    let mut map = doc.default_param_map();
    if let Some(obj) = doc.metadata.get("current_params").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(num) = v.as_f64() {
                if num.is_finite() {
                    let clamped = doc
                        .parameter_def(k)
                        .map(|p| p.clamp(num as f32))
                        .unwrap_or(num as f32);
                    map.insert(k.clone(), clamped);
                }
            }
        }
    }
    map
}

fn group_stiffness(doc: &SoulRigDocument, group_id: &str) -> f32 {
    if let Some(val) = doc
        .metadata
        .get("physics_stiffness")
        .and_then(|v| v.get(group_id))
        .and_then(|v| v.as_f64())
    {
        if val.is_finite() {
            return (val as f32).clamp(0.1, 5.0);
        }
    }
    if let Some(group) = doc.physics_groups.iter().find(|g| g.id == group_id) {
        let movable = &group.particles[group.particles.len().min(1)..];
        if !movable.is_empty() {
            let avg: f32 =
                movable.iter().map(|p| p.acceleration).sum::<f32>() / (movable.len() as f32);
            return avg.clamp(0.1, 5.0);
        }
    }
    1.0
}

pub fn build_project_summary(doc: &SoulRigDocument) -> RigProjectSummary {
    let layer_count = if !doc.layers.is_empty() {
        doc.layers.len()
    } else {
        doc.meshes.len()
    };
    RigProjectSummary {
        id: doc.id.clone(),
        name: doc.name.clone(),
        canvas_width: doc.canvas.width,
        canvas_height: doc.canvas.height,
        layer_count,
        mesh_count: doc.meshes.len(),
        deformer_count: doc.deformers.len(),
        physics_count: doc.physics_groups.len(),
        preset_id: extract_preset_id(doc),
        updated_at: doc.updated_at.clone(),
    }
}

pub fn build_project_detail(doc: &SoulRigDocument) -> RigProjectDetail {
    let layers: Vec<RigLayerDetail> = if !doc.layers.is_empty() {
        doc.layers
            .iter()
            .enumerate()
            .map(|(idx, lm)| {
                let mesh = doc.mesh_by_id(&lm.id);
                let sem = mesh.map(|m| m.semantic).unwrap_or(lm.semantic);
                RigLayerDetail {
                    id: lm.id.clone(),
                    name: lm.name.clone(),
                    semantic: semantic_part_to_str(sem),
                    side: semantic_part_side(sem).to_owned(),
                    visible: mesh.map(|m| m.visible).unwrap_or(lm.visible),
                    opacity: mesh.map(|m| m.opacity).unwrap_or(lm.opacity),
                    draw_order: mesh
                        .map(|m| m.draw_order)
                        .unwrap_or_else(|| (idx as i32 + 1) * 10),
                    clipping: lm.clipping,
                    mask_meshes: mesh.map(|m| m.mask_meshes.clone()).unwrap_or_default(),
                    invert_mask: mesh.map(|m| m.invert_mask).unwrap_or(false),
                    vertex_count: mesh.map(|m| m.positions.len()).unwrap_or(0),
                    triangle_count: mesh.map(|m| m.indices.len() / 3).unwrap_or(0),
                }
            })
            .collect()
    } else {
        doc.meshes
            .iter()
            .map(|m| RigLayerDetail {
                id: m.id.clone(),
                name: m.name.clone(),
                semantic: semantic_part_to_str(m.semantic),
                side: semantic_part_side(m.semantic).to_owned(),
                visible: m.visible,
                opacity: m.opacity,
                draw_order: m.draw_order,
                clipping: !m.mask_meshes.is_empty(),
                mask_meshes: m.mask_meshes.clone(),
                invert_mask: m.invert_mask,
                vertex_count: m.positions.len(),
                triangle_count: m.indices.len() / 3,
            })
            .collect()
    };

    let param_values = current_param_values(doc);
    let parameters: Vec<RigParameterDetail> = doc
        .parameters
        .iter()
        .map(|p| RigParameterDetail {
            id: p.id.clone(),
            name: p.name.clone(),
            min: p.min,
            default: p.default,
            max: p.max,
            value: param_values.get(&p.id).copied().unwrap_or(p.default),
        })
        .collect();

    let physics_groups: Vec<RigPhysicsGroupDetail> = doc
        .physics_groups
        .iter()
        .map(|g| RigPhysicsGroupDetail {
            id: g.id.clone(),
            name: g.name.clone(),
            stiffness: group_stiffness(doc, &g.id),
            damping: g.damping,
            wind: g.wind[0],
            gravity: g.gravity[1],
            pendulum_count: g.particles.len().saturating_sub(1),
        })
        .collect();

    let expressions: Vec<RigExpressionDetail> = doc
        .expressions
        .iter()
        .map(|e| RigExpressionDetail {
            id: e.id.clone(),
            name: e.name.clone(),
        })
        .collect();

    let vertex_count: usize = doc.meshes.iter().map(|m| m.positions.len()).sum();
    let triangle_count: usize = doc.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let stats = RigProjectStats {
        layer_count: layers.len(),
        mesh_count: doc.meshes.len(),
        deformer_count: doc.deformers.len(),
        physics_count: doc.physics_groups.len(),
        vertex_count,
        triangle_count,
    };

    RigProjectDetail {
        id: doc.id.clone(),
        name: doc.name.clone(),
        canvas_width: doc.canvas.width,
        canvas_height: doc.canvas.height,
        preset_id: extract_preset_id(doc),
        updated_at: doc.updated_at.clone(),
        layers,
        parameters,
        physics_groups,
        expressions,
        stats,
    }
}

// ============================================================================
// RigService：持久化仓库 + 热加载插件宿主 + 并发限流
// ============================================================================

pub struct RigService {
    rigs_dir: PathBuf,
    plugins: RwLock<RigPluginHost>,
    /// 串行化工程级 RMW（读-改-写）与删除操作，防止并发丢更新或复活已删工程。
    state_lock: Mutex<()>,
    /// 限制重 CPU/内存操作（import-psd / export-gif / render-frame / push-to-video）并发度。
    heavy_slots: Arc<Semaphore>,
}

impl RigService {
    pub fn open_at(data_dir: impl Into<PathBuf>) -> Result<Self, RigServiceError> {
        let data_dir = data_dir.into();
        let rigs_dir = data_dir.join("rigs");
        let plugins_dir = data_dir.join("rig-plugins");
        fs::create_dir_all(&rigs_dir)?;
        fs::create_dir_all(&plugins_dir)?;

        // 只补齐不存在的内置示例插件，绝不覆盖用户修改过的插件
        ensure_builtin_sample_plugins(&plugins_dir)?;

        // 同时兼容扫描 `<data_dir>/rigs/plugins`（如 seethrough-industrial-v3），仅当目录存在时生效
        let mut host =
            RigPluginHost::new(&plugins_dir).with_extra_plugins_dir(rigs_dir.join("plugins"));
        let _report = host.reload()?;

        Ok(Self {
            rigs_dir,
            plugins: RwLock::new(host),
            state_lock: Mutex::new(()),
            heavy_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_HEAVY_RIG_JOBS)),
        })
    }

    /// 尝试获取重 CPU 操作许可；并发已满时立即返回 503（retryable: true），防 OOM/CPU 耗尽。
    pub fn try_acquire_heavy_slot(&self) -> Result<OwnedSemaphorePermit, RigServiceError> {
        self.heavy_slots.clone().try_acquire_owned().map_err(|_| {
            RigServiceError::ServiceBusy(
                "SoulRig 绑定/渲染并发任务已达上限，请稍后重试".to_owned(),
            )
        })
    }

    fn project_dir(&self, project_id: &str) -> Result<PathBuf, RigServiceError> {
        let safe = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        Ok(self.rigs_dir.join(safe))
    }

    fn exports_dir(&self, project_id: &str) -> Result<PathBuf, RigServiceError> {
        let pdir = self.project_dir(project_id)?;
        if !pdir.is_dir() {
            return Err(RigServiceError::NotFound(format!(
                "找不到 SoulRig 工程 '{project_id}'"
            )));
        }
        let exports = pdir.join("exports");
        reject_existing_symlink(&exports)?;
        fs::create_dir_all(&exports)?;
        Ok(exports)
    }

    fn load_document_unlocked(&self, safe_pid: &str) -> Result<SoulRigDocument, RigServiceError> {
        let pdir = self.rigs_dir.join(safe_pid);
        let model_path = pdir.join("model.soulrig");
        if !model_path.is_file() {
            return Err(RigServiceError::NotFound(format!(
                "找不到 SoulRig 工程 '{safe_pid}'"
            )));
        }
        Ok(read_soulrig_file(&model_path)?)
    }

    fn load_document(&self, project_id: &str) -> Result<SoulRigDocument, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        self.load_document_unlocked(&safe_pid)
    }

    fn persist_project_unlocked(
        &self,
        doc: &SoulRigDocument,
        source_psd: Option<&[u8]>,
    ) -> Result<(), RigServiceError> {
        let pdir = self.project_dir(&doc.id)?;
        reject_existing_symlink(&pdir)?;
        let exports = pdir.join("exports");
        reject_existing_symlink(&exports)?;
        fs::create_dir_all(&exports)?;

        if let Some(psd_bytes) = source_psd {
            atomic_write_file(&pdir.join("source.psd"), psd_bytes)?;
        }

        let soulrig_bytes = write_soulrig_bytes(doc)?;
        atomic_write_file(&pdir.join("model.soulrig"), &soulrig_bytes)?;

        let summary = build_project_summary(doc);
        let meta_bytes = serde_json::to_vec_pretty(&summary)
            .map_err(|e| RigServiceError::Internal(format!("序列化 meta.json 失败：{e}")))?;
        atomic_write_file(&pdir.join("meta.json"), &meta_bytes)?;
        Ok(())
    }

    fn persist_project(
        &self,
        doc: &SoulRigDocument,
        source_psd: Option<&[u8]>,
    ) -> Result<(), RigServiceError> {
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        self.persist_project_unlocked(doc, source_psd)
    }

    fn persist_decomposed_project(
        &self,
        doc: &SoulRigDocument,
        source_png: &[u8],
        source_psd: &[u8],
        report: &DecomposeReportDto,
    ) -> Result<(), RigServiceError> {
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        let pdir = self.project_dir(&doc.id)?;
        reject_existing_symlink(&pdir)?;
        let created_pdir = !pdir.exists();

        let write_result = (|| -> Result<(), RigServiceError> {
            let exports = pdir.join("exports");
            reject_existing_symlink(&exports)?;
            fs::create_dir_all(&exports)?;

            atomic_write_file(&pdir.join("source.png"), source_png)?;
            self.persist_project_unlocked(doc, Some(source_psd))?;

            let report_bytes = serde_json::to_vec_pretty(report).map_err(|e| {
                RigServiceError::Internal(format!("序列化 decompose_report.json 失败：{e}"))
            })?;
            atomic_write_file(&pdir.join("decompose_report.json"), &report_bytes)?;
            Ok(())
        })();

        if let Err(err) = write_result {
            if created_pdir && pdir.exists() {
                if let Err(cleanup_err) = fs::remove_dir_all(&pdir) {
                    tracing::warn!(
                        project_id = %doc.id,
                        error = %cleanup_err,
                        "清理写盘失败的 SoulRig 拆层半成品目录失败"
                    );
                }
            }
            return Err(err);
        }
        Ok(())
    }

    /// 短时持插件读锁，解析 preset 与 decomposer 插件配置并克隆轻量 `RigPluginHost` 快照，随后立即释放读锁（零锁争用）。
    fn snapshot_decompose_context(
        &self,
        requested_mode: Option<RequestedDecomposeMode>,
        preset_id: Option<&str>,
        decomposer_plugin_id: Option<&str>,
    ) -> Result<DecomposePluginSnapshot, RigServiceError> {
        let host = self
            .plugins
            .read()
            .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
        let verified_preset = Self::verify_requested_preset(&host, preset_id)?;

        let explicit_plugin = decomposer_plugin_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let decomposer_loaded = match explicit_plugin {
            Some(raw_id) => {
                let safe_id = validate_identifier(raw_id, "decomposerPluginId")
                    .map_err(RigServiceError::InvalidRequest)?;
                let loaded = host.get(&safe_id).ok_or_else(|| {
                    RigServiceError::InvalidRequest(format!(
                        "找不到 decomposer 插件 '{safe_id}'（请先调用 list_plugins 或 reload_plugins 确认）"
                    ))
                })?;
                if loaded.manifest.kind != RigPluginKind::Decomposer {
                    return Err(RigServiceError::InvalidRequest(format!(
                        "插件 '{safe_id}' 类型为 {:?}，不是 decomposer",
                        loaded.manifest.kind
                    )));
                }
                if !loaded.manifest.enabled {
                    return Err(RigServiceError::InvalidRequest(format!(
                        "decomposer 插件 '{safe_id}' 当前已禁用"
                    )));
                }
                Some((loaded.manifest.clone(), loaded.plugin_dir.clone()))
            }
            None => {
                let decomposers = host.list_decomposers();
                let picked = match requested_mode {
                    Some(RequestedDecomposeMode::IndustrialV4) => decomposers
                        .iter()
                        .find(|d| d.enabled && is_industrial_v4_plugin(&d.id, &d.config))
                        .or_else(|| {
                            decomposers
                                .iter()
                                .find(|d| d.enabled && d.id == "seethrough-industrial-v3")
                        })
                        .or_else(|| {
                            decomposers.iter().find(|d| {
                                d.enabled
                                    && d.config
                                        .get("industrial_engine")
                                        .and_then(|v| v.as_str())
                                        == Some("seethrough_cloud_v3")
                            })
                        })
                        .or_else(|| {
                            decomposers
                                .iter()
                                .find(|d| d.enabled && d.id == "soulrig-hybrid-decomposer")
                        })
                        .or_else(|| decomposers.iter().find(|d| d.enabled)),
                    Some(RequestedDecomposeMode::IndustrialV3) => decomposers
                        .iter()
                        .find(|d| d.enabled && d.id == "seethrough-industrial-v3")
                        .or_else(|| {
                            decomposers.iter().find(|d| {
                                d.enabled
                                    && d.config
                                        .get("industrial_engine")
                                        .and_then(|v| v.as_str())
                                        == Some("seethrough_cloud_v3")
                            })
                        })
                        .or_else(|| {
                            decomposers
                                .iter()
                                .find(|d| d.enabled && d.id == "soulrig-hybrid-decomposer")
                        })
                        .or_else(|| decomposers.iter().find(|d| d.enabled)),
                    _ => decomposers
                        .iter()
                        .find(|d| d.enabled && d.id == "soulrig-hybrid-decomposer")
                        .or_else(|| decomposers.iter().find(|d| d.enabled)),
                };
                picked.and_then(|d| {
                    host.get(&d.id)
                        .map(|loaded| (loaded.manifest.clone(), loaded.plugin_dir.clone()))
                })
            }
        };

        let mut selected_plugin_id: Option<String> = None;
        let mut selected_plugin_dir: Option<PathBuf> = None;
        let mut is_v4_plugin = false;
        let mut default_mode = RequestedDecomposeMode::HybridCloud;
        let mut default_max_dim: u32 = 1024;
        let mut has_explicit_max_dim = false;
        let mut min_align_ncc: f32 = MIN_CLOUD_ALIGN_NCC;
        let mut cloud_slots: Vec<String> = vec![
            "face_clean".to_owned(),
            "eyes_sclera_clean".to_owned(),
            "mouth_open_ref".to_owned(),
        ];
        let mut plate_prompt_overrides: HashMap<String, String> = HashMap::new();
        let mut python_executable: Option<String> = None;
        let mut decomposer_script: Option<String> = None;
        let mut decomposer_script_v4: Option<String> = None;
        let mut sam_checkpoint: Option<String> = None;

        if let Some((manifest, plugin_dir)) = decomposer_loaded {
            let v4_plug = is_industrial_v4_plugin(&manifest.id, &manifest.config);
            let v3_plug = manifest.id == "seethrough-industrial-v3"
                || manifest
                    .config
                    .get("industrial_engine")
                    .and_then(|v| v.as_str())
                    == Some("seethrough_cloud_v3");
            is_v4_plugin = v4_plug;
            selected_plugin_id = Some(manifest.id.clone());
            selected_plugin_dir = Some(plugin_dir);

            if let Some(m) = manifest.config.get("default_mode").and_then(|v| v.as_str()) {
                match m {
                    "industrial_v4" => default_mode = RequestedDecomposeMode::IndustrialV4,
                    "industrial_v3" => default_mode = RequestedDecomposeMode::IndustrialV3,
                    "hybrid_cloud" => default_mode = RequestedDecomposeMode::HybridCloud,
                    "local_fast" => default_mode = RequestedDecomposeMode::LocalFast,
                    _ => {}
                }
            }
            if v4_plug
                && (explicit_plugin.is_some()
                    || requested_mode == Some(RequestedDecomposeMode::IndustrialV4))
            {
                default_mode = RequestedDecomposeMode::IndustrialV4;
            } else if v3_plug
                && (explicit_plugin.is_some()
                    || requested_mode == Some(RequestedDecomposeMode::IndustrialV3))
            {
                default_mode = RequestedDecomposeMode::IndustrialV3;
            }

            if let Some(dim) = manifest
                .config
                .get("max_dim")
                .or_else(|| manifest.config.get("default_max_dim"))
                .and_then(|v| v.as_u64())
            {
                default_max_dim = (dim as u32).clamp(256, 2048);
                has_explicit_max_dim = true;
            }
            if let Some(ncc) = manifest.config.get("min_align_ncc").and_then(|v| v.as_f64()) {
                if ncc.is_finite() && (0.0..=1.0).contains(&ncc) {
                    min_align_ncc = ncc as f32;
                }
            }
            if let Some(arr) = manifest.config.get("cloud_slots").and_then(|v| v.as_array()) {
                let mut parsed = Vec::new();
                for item in arr {
                    if let Some(slot) = item.as_str() {
                        if is_valid_decomposer_cloud_slot(slot) && !parsed.iter().any(|s| s == slot)
                        {
                            parsed.push(slot.to_owned());
                        }
                    }
                }
                if !parsed.is_empty() {
                    cloud_slots = parsed;
                }
            }
            if let Some(prompts_obj) = manifest
                .config
                .get("plate_prompts")
                .and_then(|v| v.as_object())
            {
                for (slot, val) in prompts_obj {
                    if let Some(text) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        plate_prompt_overrides.insert(slot.clone(), text.to_owned());
                    }
                }
            }
            python_executable = manifest
                .config
                .get("python_executable")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            decomposer_script = manifest
                .config
                .get("decomposer_script")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            decomposer_script_v4 = manifest
                .config
                .get("decomposer_script_v4")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            sam_checkpoint = manifest
                .config
                .get("sam_checkpoint")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }

        let host_snapshot = host.clone();
        drop(host);

        Ok(DecomposePluginSnapshot {
            host: host_snapshot,
            preset_id: verified_preset,
            decomposer_plugin_id: selected_plugin_id,
            plugin_dir: selected_plugin_dir,
            is_v4_plugin,
            default_mode,
            default_max_dim,
            has_explicit_max_dim,
            min_align_ncc,
            cloud_slots,
            plate_prompt_overrides,
            python_executable,
            decomposer_script,
            decomposer_script_v4,
            sam_checkpoint,
        })
    }

    fn verify_requested_preset(
        host: &RigPluginHost,
        preset_id: Option<&str>,
    ) -> Result<Option<String>, RigServiceError> {
        let Some(raw) = preset_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let safe = validate_identifier(raw, "presetId").map_err(RigServiceError::InvalidRequest)?;
        if host.resolve_rig_preset(Some(&safe)).is_none() {
            return Err(RigServiceError::InvalidRequest(format!(
                "找不到已启用的 rig_preset 插件 '{safe}'（请先调用 reload_plugins 或 list_plugins 确认）"
            )));
        }
        Ok(Some(safe))
    }

    pub fn list_projects(&self) -> Result<Vec<RigProjectSummary>, RigServiceError> {
        if !self.rigs_dir.exists() {
            return Ok(Vec::new());
        }
        let mut projects = Vec::new();
        for entry in fs::read_dir(&self.rigs_dir)? {
            let entry = match entry {
                Ok(e) => e,
                Err(err) => {
                    tracing::warn!(error = %err, "读取 SoulRig 工程目录项失败");
                    continue;
                }
            };
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("<unknown>");
            if dir_name.eq_ignore_ascii_case("plugins")
                || dir_name.eq_ignore_ascii_case("_industrial_jobs")
                || dir_name.starts_with('_')
            {
                continue;
            }
            let meta_path = path.join("meta.json");
            if meta_path.exists() {
                match fs::read(&meta_path)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| {
                        serde_json::from_slice::<RigProjectSummary>(&bytes)
                            .map_err(|e| e.to_string())
                    }) {
                    Ok(summary) => {
                        projects.push(summary);
                        continue;
                    }
                    Err(err) => {
                        tracing::warn!(
                            project_dir = dir_name,
                            error = %err,
                            "SoulRig meta.json 读取或解析损坏，尝试回退读取 model.soulrig"
                        );
                    }
                }
            }
            let model_path = path.join("model.soulrig");
            if model_path.is_file() {
                match read_soulrig_file(&model_path) {
                    Ok(doc) => projects.push(build_project_summary(&doc)),
                    Err(err) => {
                        tracing::warn!(
                            project_dir = dir_name,
                            error = %err,
                            "跳过损坏的 SoulRig 工程目录（model.soulrig 无法解析）"
                        );
                    }
                }
            } else {
                tracing::warn!(
                    project_dir = dir_name,
                    "跳过缺少 meta.json 与 model.soulrig 的异常 SoulRig 目录"
                );
            }
        }
        projects.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        Ok(projects)
    }

    pub fn get_project(&self, project_id: &str) -> Result<RigProjectDetail, RigServiceError> {
        let doc = self.load_document(project_id)?;
        Ok(build_project_detail(&doc))
    }

    pub fn delete_project(&self, project_id: &str) -> Result<RigDeleteResponse, RigServiceError> {
        let safe = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        let pdir = self.rigs_dir.join(&safe);
        reject_existing_symlink(&pdir)?;
        if !pdir.exists() {
            return Err(RigServiceError::NotFound(format!(
                "找不到 SoulRig 工程 '{safe}'"
            )));
        }
        if !pdir.is_dir()
            || (!pdir.join("model.soulrig").is_file() && !pdir.join("meta.json").is_file())
        {
            return Err(RigServiceError::InvalidRequest(format!(
                "目录 '{safe}' 缺少 model.soulrig 或 meta.json，不是合法 SoulRig 工程目录，拒绝删除"
            )));
        }
        fs::remove_dir_all(&pdir)?;
        Ok(RigDeleteResponse {
            deleted: true,
            id: safe,
        })
    }

    pub fn create_demo(
        &self,
        req: CreateDemoRequest,
    ) -> Result<RigProjectDetail, RigServiceError> {
        let project_name = sanitize_project_name(req.name.as_deref(), "SoulRig 演示角色")?;
        let (psd_doc, psd_bytes) = generate_demo_character_psd()?;

        let doc = {
            let host = self
                .plugins
                .read()
                .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
            let preset_id = Self::verify_requested_preset(&host, req.preset_id.as_deref())?;
            let opts = AutoRigOptions {
                project_name,
                preset_id,
                ..Default::default()
            };
            auto_rig_from_layers(
                &psd_doc.layers,
                psd_doc.width,
                psd_doc.height,
                &opts,
                Some(&host),
            )?
        };

        self.persist_project(&doc, Some(&psd_bytes))?;
        Ok(build_project_detail(&doc))
    }

    pub fn import_psd(&self, req: ImportPsdRequest) -> Result<RigProjectDetail, RigServiceError> {
        let raw_b64 = req.psd_base64.trim();
        if raw_b64.is_empty() {
            return Err(RigServiceError::InvalidRequest(
                "psdBase64 不能为空".to_owned(),
            ));
        }
        let psd_bytes = base64_decode_bounded(raw_b64, MAX_IMPORT_PSD_BYTES).map_err(|err| {
            match err {
                Base64DecodeError::TooLarge => RigServiceError::PayloadTooLarge(
                    "PSD 文件解码后超过 32 MiB 上限".to_owned(),
                ),
                Base64DecodeError::Invalid => {
                    RigServiceError::InvalidRequest("psdBase64 不是合法的 Base64 字符串".to_owned())
                }
            }
        })?;
        if psd_bytes.len() < 4 || &psd_bytes[0..4] != b"8BPS" {
            return Err(RigServiceError::InvalidRequest(
                "仅接受标准 Adobe PSD 文件（缺少 8BPS 文件头魔数）".to_owned(),
            ));
        }

        let project_name = sanitize_project_name(req.name.as_deref(), "导入 PSD 角色")?;
        let doc = {
            let host = self
                .plugins
                .read()
                .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
            let preset_id = Self::verify_requested_preset(&host, req.preset_id.as_deref())?;
            let opts = AutoRigOptions {
                project_name,
                preset_id,
                ..Default::default()
            };
            import_psd_and_auto_rig(&psd_bytes, &opts, Some(&host))?
        };

        self.persist_project(&doc, Some(&psd_bytes))?;
        Ok(build_project_detail(&doc))
    }

    pub fn auto_rig(
        &self,
        project_id: &str,
        req: AutoRigRequest,
    ) -> Result<RigProjectDetail, RigServiceError> {
        let safe_id = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;

        // 1. 在状态锁内一致性读取原文档和 source.psd，随后释放锁再做重计算
        let (prev_doc, psd_bytes) = {
            let _guard = self
                .state_lock
                .lock()
                .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
            let prev = self.load_document_unlocked(&safe_id)?;
            let source_psd_path = self.rigs_dir.join(&safe_id).join("source.psd");
            let psd = if source_psd_path.is_file() {
                fs::read(&source_psd_path)?
            } else {
                let reconstructed = build_psd_from_document(&prev, None)?;
                write_psd(&reconstructed)?
            };
            (prev, psd)
        };

        // 2. 将手工 overrides 解析为 LayerSemanticOverride 并校验目标层存在，直通 AutoRigOptions.layer_overrides
        let psd_doc = read_psd(&psd_bytes)?;
        let mut layer_overrides: HashMap<String, LayerSemanticOverride> =
            HashMap::with_capacity(req.overrides.len());
        for (raw_key, ov) in &req.overrides {
            let key = raw_key.trim();
            if key.is_empty() {
                return Err(RigServiceError::InvalidRequest(
                    "overrides 中的图层标识不能为空".to_owned(),
                ));
            }
            let matched = psd_doc.layers.iter().enumerate().any(|(idx, layer)| {
                let mesh_id = format!("mesh_{:02}", idx + 1);
                mesh_id == key
                    || layer.layer_id.map(|id| id.to_string()).as_deref() == Some(key)
                    || layer.name == key
            });
            if !matched {
                return Err(RigServiceError::NotFound(format!(
                    "找不到可覆写的图层 '{key}'"
                )));
            }
            let semantic = match ov.semantic.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw_sem) => Some(parse_semantic_part(raw_sem)?),
                None => None,
            };
            let side = match ov.side.as_deref() {
                Some(raw_side) => Some(parse_body_side(raw_side)?),
                None => None,
            };
            layer_overrides.insert(
                key.to_owned(),
                LayerSemanticOverride {
                    semantic,
                    side,
                    visible: ov.visible,
                },
            );
        }

        // 3. 在插件读锁下执行自动绑定（overrides 直通网格/Deformer/自动遮罩装配）
        let mut new_doc = {
            let host = self
                .plugins
                .read()
                .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
            let preset_id = Self::verify_requested_preset(&host, req.preset_id.as_deref())?;
            let opts = AutoRigOptions {
                project_name: prev_doc.name.clone(),
                preset_id,
                layer_overrides,
                ..Default::default()
            };
            auto_rig_from_layers(
                &psd_doc.layers,
                psd_doc.width,
                psd_doc.height,
                &opts,
                Some(&host),
            )?
        };

        // 保留原工程标识与创建时间
        new_doc.id = prev_doc.id.clone();
        new_doc.created_at = prev_doc.created_at.clone();
        new_doc.updated_at = now_rfc3339();
        if !req.overrides.is_empty() {
            if let Ok(val) = serde_json::to_value(&req.overrides) {
                new_doc.metadata.insert("manual_overrides".to_owned(), val);
            }
        }

        // 4. 落盘前重新获取状态锁并核验工程目录未被并发删除，防止复活已删工程
        {
            let _guard = self
                .state_lock
                .lock()
                .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
            let pdir = self.rigs_dir.join(&safe_id);
            if !pdir.is_dir() || !pdir.join("model.soulrig").is_file() {
                return Err(RigServiceError::NotFound(format!(
                    "SoulRig 工程 '{safe_id}' 已被删除，取消自动绑定写回"
                )));
            }
            self.persist_project_unlocked(&new_doc, None)?;
        }
        Ok(build_project_detail(&new_doc))
    }

    pub fn update_layer(
        &self,
        project_id: &str,
        layer_id: &str,
        req: UpdateLayerRequest,
    ) -> Result<RigProjectDetail, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let safe_lid =
            validate_identifier(layer_id, "layerId").map_err(RigServiceError::InvalidRequest)?;
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        let mut doc = self.load_document_unlocked(&safe_pid)?;
        apply_layer_update(&mut doc, &safe_lid, req)?;
        doc.updated_at = now_rfc3339();
        self.persist_project_unlocked(&doc, None)?;
        Ok(build_project_detail(&doc))
    }

    pub fn update_parameters(
        &self,
        project_id: &str,
        req: UpdateParametersRequest,
    ) -> Result<RigProjectDetail, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        let mut doc = self.load_document_unlocked(&safe_pid)?;

        let mut current = current_param_values(&doc);
        for (param_id, val) in req.values {
            if !val.is_finite() {
                return Err(RigServiceError::InvalidRequest(format!(
                    "参数 '{param_id}' 的值必须是有限数字（禁止 NaN / Infinity）"
                )));
            }
            let Some(pdef) = doc.parameters.iter().find(|p| p.id == param_id) else {
                return Err(RigServiceError::InvalidRequest(format!(
                    "未知参数 ID '{param_id}'"
                )));
            };
            // 仅将调节值写入 current_params，严禁篡改 ParameterDef.default 出厂默认值与物理零点！
            let clamped = pdef.clamp(val);
            current.insert(param_id, clamped);
        }

        let mut json_map = serde_json::Map::new();
        for (k, v) in current {
            json_map.insert(k, serde_json::json!(v));
        }
        doc.metadata
            .insert("current_params".to_owned(), serde_json::Value::Object(json_map));
        doc.updated_at = now_rfc3339();
        self.persist_project_unlocked(&doc, None)?;
        Ok(build_project_detail(&doc))
    }

    pub fn update_physics(
        &self,
        project_id: &str,
        req: UpdatePhysicsRequest,
    ) -> Result<RigProjectDetail, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let target_group = match req.group_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(gid) => {
                Some(validate_identifier(gid, "groupId").map_err(RigServiceError::InvalidRequest)?)
            }
            None => None,
        };

        let check_finite = |name: &str, val: f32| -> Result<f32, RigServiceError> {
            if !val.is_finite() {
                return Err(RigServiceError::InvalidRequest(format!(
                    "物理参数 '{name}' 必须是有限数字（禁止 NaN / Infinity）"
                )));
            }
            Ok(val)
        };

        let stiffness_val = req
            .stiffness
            .map(|v| check_finite("stiffness", v).map(|x| x.clamp(0.1, 5.0)))
            .transpose()?;
        let damping_val = req
            .damping
            .map(|v| check_finite("damping", v).map(|x| x.clamp(0.5, 20.0)))
            .transpose()?;
        let wind_val = match req.wind {
            None => None,
            Some(ScalarOrVec2::Scalar(x)) => {
                let x = check_finite("wind", x)?.clamp(-5.0, 5.0);
                Some((x, None))
            }
            Some(ScalarOrVec2::Vec2([x, y])) => {
                let x = check_finite("wind[0]", x)?.clamp(-5.0, 5.0);
                let y = check_finite("wind[1]", y)?.clamp(-5.0, 5.0);
                Some((x, Some(y)))
            }
        };
        let gravity_val = match req.gravity {
            None => None,
            Some(ScalarOrVec2::Scalar(y)) => {
                let y = check_finite("gravity", y)?.clamp(-5.0, 5.0);
                Some((None, y))
            }
            Some(ScalarOrVec2::Vec2([x, y])) => {
                let x = check_finite("gravity[0]", x)?.clamp(-5.0, 5.0);
                let y = check_finite("gravity[1]", y)?.clamp(-5.0, 5.0);
                Some((Some(x), y))
            }
        };

        let _guard = self
            .state_lock
            .lock()
            .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
        let mut doc = self.load_document_unlocked(&safe_pid)?;
        if let Some(ref gid) = target_group {
            if !doc.physics_groups.iter().any(|g| &g.id == gid) {
                return Err(RigServiceError::NotFound(format!(
                    "找不到物理组 '{gid}'"
                )));
            }
        }

        let mut stiffness_map = doc
            .metadata
            .get("physics_stiffness")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();

        for g in &mut doc.physics_groups {
            if let Some(ref gid) = target_group {
                if &g.id != gid {
                    continue;
                }
            }
            if let Some(d) = damping_val {
                g.damping = d;
            }
            if let Some((wx, wy)) = wind_val {
                g.wind[0] = wx;
                if let Some(y) = wy {
                    g.wind[1] = y;
                }
            }
            if let Some((gx, gy)) = gravity_val {
                if let Some(x) = gx {
                    g.gravity[0] = x;
                }
                g.gravity[1] = gy;
            }
            if let Some(stiff) = stiffness_val {
                let start = g.particles.len().min(1);
                let movable = &mut g.particles[start..];
                if !movable.is_empty() {
                    let prev_avg =
                        movable.iter().map(|p| p.acceleration).sum::<f32>() / (movable.len() as f32);
                    let ratio = if prev_avg > 1e-4 { stiff / prev_avg } else { stiff };
                    for p in movable.iter_mut() {
                        p.acceleration = (p.acceleration * ratio).clamp(0.2, 4.0);
                    }
                }
                stiffness_map.insert(g.id.clone(), serde_json::json!(stiff));
            }
        }

        if !stiffness_map.is_empty() {
            doc.metadata.insert(
                "physics_stiffness".to_owned(),
                serde_json::Value::Object(stiffness_map),
            );
        }
        doc.updated_at = now_rfc3339();
        self.persist_project_unlocked(&doc, None)?;
        Ok(build_project_detail(&doc))
    }

    pub fn export_soulrig_bytes(
        &self,
        project_id: &str,
    ) -> Result<(String, Vec<u8>), RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let doc = self.load_document(&safe_pid)?;
        let bytes = write_soulrig_bytes(&doc)?;
        Ok((format!("{safe_pid}.soulrig"), bytes))
    }

    pub fn export_soulrig_to_disk(
        &self,
        project_id: &str,
    ) -> Result<ExportSoulrigResponse, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let doc = self.load_document(&safe_pid)?;
        let exports = self.exports_dir(&safe_pid)?;
        let (file_name, saved_path) =
            resolve_safe_export_target(&exports, &format!("{safe_pid}.soulrig"))?;
        let bytes = write_soulrig_bytes(&doc)?;
        let crc = compute_crc32(&bytes);
        atomic_write_file(&saved_path, &bytes)?;
        Ok(ExportSoulrigResponse {
            file_name,
            saved_path: saved_path.to_string_lossy().into_owned(),
            byte_len: bytes.len() as u64,
            crc32_hex: format!("{crc:08x}"),
        })
    }

    pub fn export_psd_bytes(
        &self,
        project_id: &str,
    ) -> Result<(String, Vec<u8>, usize), RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let (doc, source_bytes) = {
            let _guard = self
                .state_lock
                .lock()
                .map_err(|_| RigServiceError::Internal("SoulRig 状态锁损坏".to_owned()))?;
            let doc = self.load_document_unlocked(&safe_pid)?;
            let source_path = self.rigs_dir.join(&safe_pid).join("source.psd");
            let source = if source_path.is_file() {
                Some(fs::read(&source_path)?)
            } else {
                None
            };
            (doc, source)
        };
        let psd_doc = build_psd_from_document(&doc, source_bytes.as_deref())?;
        let layer_count = psd_doc.layers.len();
        let bytes = write_psd(&psd_doc)?;
        Ok((format!("{safe_pid}.psd"), bytes, layer_count))
    }

    pub fn export_psd_to_disk(
        &self,
        project_id: &str,
    ) -> Result<ExportPsdResponse, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let (raw_file_name, bytes, layer_count) = self.export_psd_bytes(&safe_pid)?;
        let exports = self.exports_dir(&safe_pid)?;
        let (file_name, saved_path) = resolve_safe_export_target(&exports, &raw_file_name)?;
        atomic_write_file(&saved_path, &bytes)?;
        Ok(ExportPsdResponse {
            file_name,
            saved_path: saved_path.to_string_lossy().into_owned(),
            byte_len: bytes.len() as u64,
            layer_count,
        })
    }

    pub fn export_gif_to_disk(
        &self,
        project_id: &str,
        req: &ExportGifRequest,
        core: &StudioCore,
    ) -> Result<(ExportGifResponse, Vec<u8>), RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let (preset, motion_slug) = parse_motion_preset(req.motion.as_deref())?;
        let width = req.width.unwrap_or(320);
        let height = req.height.unwrap_or(400);
        let fps = req.fps.unwrap_or(12);
        let frames = req.frames.unwrap_or(24);
        let save_to_gallery = req.save_to_gallery.unwrap_or(true);

        if !(64..=1024).contains(&width) || !(64..=1024).contains(&height) {
            return Err(RigServiceError::InvalidRequest(
                "GIF 导出尺寸 width / height 必须在 64..=1024 范围内".to_owned(),
            ));
        }
        if !(4..=30).contains(&fps) {
            return Err(RigServiceError::InvalidRequest(
                "GIF 导出帧率 fps 必须在 4..=30 范围内".to_owned(),
            ));
        }
        if !(4..=60).contains(&frames) {
            return Err(RigServiceError::InvalidRequest(
                "GIF 导出帧数 frames 必须在 4..=60 范围内".to_owned(),
            ));
        }

        let doc = self.load_document(&safe_pid)?;
        let delay_ms = (1000u32 / fps).max(20) as u16;
        let gif_bytes = export_preview_gif(&doc, preset, width, height, frames, delay_ms)?;

        let exports = self.exports_dir(&safe_pid)?;
        let (file_name, saved_path) =
            resolve_safe_export_target(&exports, &format!("{safe_pid}-{motion_slug}.gif"))?;
        atomic_write_file(&saved_path, &gif_bytes)?;

        let (job_id, asset_id, gallery_note) = if save_to_gallery {
            let title = format!("SoulRig · {} ({motion_slug})", doc.name);
            match core.import_gallery_image(Uuid::new_v4(), &title, "soulrig", &gif_bytes) {
                Ok(receipt) => {
                    let aid = receipt.artifacts.first().map(|a| a.asset_id.clone());
                    (Some(receipt.job_id.to_string()), aid, None)
                }
                Err(err) => {
                    tracing::warn!(project_id = %safe_pid, error = %err, "SoulRig GIF 入图库失败");
                    (
                        None,
                        None,
                        Some(format!("GIF 已导出到磁盘，但收录作品图库失败：{err}")),
                    )
                }
            }
        } else {
            (None, None, None)
        };

        let resp = ExportGifResponse {
            file_name,
            saved_path: saved_path.to_string_lossy().into_owned(),
            byte_len: gif_bytes.len() as u64,
            width,
            height,
            frames,
            fps,
            motion: motion_slug.to_owned(),
            job_id,
            asset_id,
            gallery_note,
        };
        Ok((resp, gif_bytes))
    }

    pub fn list_motions(&self) -> RigMotionListResponse {
        let motions = builtin_motion_clips()
            .iter()
            .map(MotionClipSummaryDto::from)
            .collect();
        RigMotionListResponse { motions }
    }

    pub fn render_motion_gif_to_disk(
        &self,
        project_id: &str,
        req: &RenderMotionGifRequest,
        core: &StudioCore,
    ) -> Result<(RenderMotionGifResponse, Vec<u8>), RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let width = req.width.unwrap_or(360);
        let height = req.height.unwrap_or(480);
        let fps = req.fps.unwrap_or(12);
        let save_to_gallery = req.save_to_gallery.unwrap_or(false);
        let include_base64 = req.include_base64.unwrap_or(true);
        let max_inline_bytes = req
            .max_bytes
            .unwrap_or(MAX_INLINE_MOTION_GIF_BYTES)
            .min(MAX_INLINE_MOTION_GIF_BYTES);

        if !(64..=1024).contains(&width) || !(64..=1024).contains(&height) {
            return Err(RigServiceError::InvalidRequest(
                "3D 动作 GIF 渲染尺寸 width / height 必须在 64..=1024 范围内".to_owned(),
            ));
        }
        if !(5..=30).contains(&fps) {
            return Err(RigServiceError::InvalidRequest(
                "3D 动作 GIF 帧率 fps 必须在 5..=30 范围内".to_owned(),
            ));
        }

        let requested_ids: Vec<String> = match req.motion_ids.as_ref() {
            Some(ids) => {
                if ids.is_empty() || ids.len() > MAX_MOTION_REEL_CLIPS {
                    return Err(RigServiceError::InvalidRequest(format!(
                        "motionIds 必须包含 1..={MAX_MOTION_REEL_CLIPS} 条动作 ID"
                    )));
                }
                let mut out = Vec::with_capacity(ids.len());
                for raw in ids {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(RigServiceError::InvalidRequest(
                            "motionIds 中不允许出现空白动作 ID".to_owned(),
                        ));
                    }
                    out.push(trimmed.to_owned());
                }
                out
            }
            None => {
                let single = req
                    .motion_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        req.motion
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("wave_hello");
                vec![single.to_owned()]
            }
        };

        if requested_ids.is_empty() {
            return Err(RigServiceError::InvalidRequest(
                "请至少指定一个有效的动作 motionId 或 motionIds".to_owned(),
            ));
        }

        let mut clips = Vec::with_capacity(requested_ids.len());
        let mut resolved_ids = Vec::with_capacity(requested_ids.len());
        for raw_id in &requested_ids {
            let clip = find_builtin_motion(raw_id).ok_or_else(|| {
                let available: Vec<String> =
                    builtin_motion_clips().into_iter().map(|c| c.id).collect();
                RigServiceError::InvalidRequest(format!(
                    "未知内置 3D 动作 '{raw_id}'（可选：{}）",
                    available.join(" / ")
                ))
            })?;
            resolved_ids.push(clip.id.clone());
            clips.push(clip);
        }

        let (ambient, _) = parse_ambient_light_preset(req.ambient_preset.as_deref())?;
        let total_duration_sec: f32 = clips.iter().map(|c| c.duration_sec).sum();
        let doc = self.load_document(&safe_pid)?;
        let render_fps = fps.clamp(5, 30) as u16;
        let gif_bytes = if !ambient.is_neutral() {
            render_motion_clips_gif_with_ambient(&doc, &clips, width, height, render_fps, ambient)?
        } else if clips.len() == 1 {
            render_motion_gif(&doc, &clips[0], width, height, render_fps)?
        } else {
            render_motion_reel_gif(&doc, &clips, width, height, render_fps)?
        };

        let slug = if resolved_ids.len() == 1 {
            resolved_ids[0].clone()
        } else {
            format!("reel-{}", resolved_ids.len())
        };
        let exports = self.exports_dir(&safe_pid)?;
        let (file_name, saved_path) =
            resolve_safe_export_target(&exports, &format!("{safe_pid}-motion-{slug}.gif"))?;
        atomic_write_file(&saved_path, &gif_bytes)?;

        let (job_id, asset_id, gallery_note) = if save_to_gallery {
            let title = format!("SoulRig · {} ({})", doc.name, resolved_ids.join("+"));
            match core.import_gallery_image(Uuid::new_v4(), &title, "soulrig", &gif_bytes) {
                Ok(receipt) => {
                    let aid = receipt.artifacts.first().map(|a| a.asset_id.clone());
                    (Some(receipt.job_id.to_string()), aid, None)
                }
                Err(err) => {
                    tracing::warn!(project_id = %safe_pid, error = %err, "SoulRig 3D 动作 GIF 入图库失败");
                    (
                        None,
                        None,
                        Some(format!("动作 GIF 已导出到磁盘，但收录作品图库失败：{err}")),
                    )
                }
            }
        } else {
            (None, None, None)
        };

        let (gif_base64, gif_base64_omitted) = if !include_base64 {
            (None, None)
        } else if gif_bytes.len() <= max_inline_bytes {
            (Some(base64_encode(&gif_bytes)), None)
        } else {
            (None, Some(true))
        };

        let resp = RenderMotionGifResponse {
            file_name,
            saved_path: saved_path.to_string_lossy().into_owned(),
            byte_len: gif_bytes.len() as u64,
            width,
            height,
            fps: render_fps as u32,
            motion_ids: resolved_ids,
            duration_sec: total_duration_sec,
            job_id,
            asset_id,
            gallery_note,
            gif_base64,
            gif_base64_omitted,
        };
        Ok((resp, gif_bytes))
    }

    pub fn render_frame_png_bytes(
        &self,
        project_id: &str,
        req: &RenderFrameRequest,
    ) -> Result<Vec<u8>, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let width = req.width.unwrap_or(512);
        let height = req.height.unwrap_or(640);
        if !(64..=2048).contains(&width) || !(64..=2048).contains(&height) {
            return Err(RigServiceError::InvalidRequest(
                "渲染帧尺寸 width / height 必须在 64..=2048 范围内".to_owned(),
            ));
        }

        let doc = self.load_document(&safe_pid)?;
        let mut params = current_param_values(&doc);
        if let Some(overrides) = &req.params {
            for (k, &v) in overrides {
                if !v.is_finite() {
                    return Err(RigServiceError::InvalidRequest(format!(
                        "渲染参数 '{k}' 必须是有限数字"
                    )));
                }
                let clamped = doc.parameter_def(k).map(|p| p.clamp(v)).unwrap_or(v);
                params.insert(k.clone(), clamped);
            }
        }
        let (ambient, _) = parse_ambient_light_preset(req.ambient_preset.as_deref())?;
        let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
        let bg = if req.transparent.unwrap_or(true) {
            None
        } else {
            Some([244u8, 246, 252, 255])
        };
        if ambient.is_neutral() {
            Ok(render_frame_png(&doc, &evaluated, width, height, bg)?)
        } else {
            let raster = CpuRasterizer::from_document(&doc)?;
            let rgba = raster.render_rgba_with_ambient(&doc, &evaluated, width, height, bg, ambient)?;
            studio_core::encode_rgba_png(&rgba, width, height).map_err(RigServiceError::Internal)
        }
    }

    pub fn render_motion_keyframe_png(
        &self,
        project_id: &str,
        preset: MotionPreset,
        width: u32,
        height: u32,
    ) -> Result<(String, PathBuf), RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let doc = self.load_document(&safe_pid)?;
        let mut params = current_param_values(&doc);
        sample_motion_preset_params(&doc, preset, 0.15, &mut params);
        let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
        let png = render_frame_png(&doc, &evaluated, width, height, Some([244, 246, 252, 255]))?;
        let exports = self.exports_dir(&safe_pid)?;
        let (_, frame_path) =
            resolve_safe_export_target(&exports, &format!("{safe_pid}-video-frame.png"))?;
        atomic_write_file(&frame_path, &png)?;
        Ok((doc.name, frame_path))
    }

    pub fn list_plugins(&self) -> Result<RigPluginListResponse, RigServiceError> {
        let host = self
            .plugins
            .read()
            .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
        let plugins = host.manifests().into_iter().map(RigPluginDto::from).collect();
        Ok(RigPluginListResponse {
            plugins_dir: host.plugins_dir().to_string_lossy().into_owned(),
            plugins,
        })
    }

    pub fn reload_plugins(&self) -> Result<RigPluginReloadResponse, RigServiceError> {
        let mut host = self
            .plugins
            .write()
            .map_err(|_| RigServiceError::Internal("插件宿主写锁损坏".to_owned()))?;
        let report = host.reload()?;
        let plugins = host.manifests().into_iter().map(RigPluginDto::from).collect();
        Ok(RigPluginReloadResponse {
            report: report.into(),
            plugins,
        })
    }

    pub fn toggle_plugin(
        &self,
        plugin_id: &str,
        enabled: bool,
    ) -> Result<TogglePluginResponse, RigServiceError> {
        let safe_plugin_id = validate_identifier(plugin_id, "pluginId")
            .map_err(RigServiceError::InvalidRequest)?;
        let mut host = self
            .plugins
            .write()
            .map_err(|_| RigServiceError::Internal("插件宿主写锁损坏".to_owned()))?;
        let manifest = host.set_enabled(&safe_plugin_id, enabled)?;
        Ok(TogglePluginResponse {
            plugin: manifest.into(),
        })
    }

    pub fn run_exporter_plugin(
        &self,
        project_id: &str,
        plugin_id: &str,
        req: RunExporterPluginRequest,
    ) -> Result<RunExporterPluginResponse, RigServiceError> {
        let safe_pid = validate_project_id(project_id).map_err(RigServiceError::InvalidRequest)?;
        let safe_plugin_id = validate_identifier(plugin_id, "pluginId")
            .map_err(RigServiceError::InvalidRequest)?;
        let doc = self.load_document(&safe_pid)?;
        let exports = self.exports_dir(&safe_pid)?;

        // 仅短暂持读锁克隆 LoadedPlugin 与 plugins_root，随后立即释放 RwLock，绝不持锁阻塞等待外部进程！
        let (loaded, plugins_root, default_name) = {
            let host = self
                .plugins
                .read()
                .map_err(|_| RigServiceError::Internal("插件宿主读锁损坏".to_owned()))?;
            let loaded = host.get(&safe_plugin_id).ok_or_else(|| {
                RigServiceError::NotFound(format!("找不到导出插件 '{safe_plugin_id}'"))
            })?;
            if loaded.manifest.kind != RigPluginKind::Exporter {
                return Err(RigServiceError::InvalidRequest(format!(
                    "插件 '{safe_plugin_id}' 类型为 {:?}，不是 exporter",
                    loaded.manifest.kind
                )));
            }
            if !loaded.manifest.enabled {
                return Err(RigServiceError::InvalidRequest(format!(
                    "导出插件 '{safe_plugin_id}' 当前已禁用"
                )));
            }
            let default_name =
                default_exporter_filename(&safe_pid, &safe_plugin_id, &loaded.manifest);
            (loaded.clone(), loaded.root_dir().to_path_buf(), default_name)
        };

        let requested_name = req
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&default_name);
        let (safe_file_name, output_path) = resolve_safe_export_target(&exports, requested_name)?;

        let outcome: ExportPluginOutcome =
            run_loaded_exporter(&loaded, &plugins_root, &doc, &output_path)?;
        Ok(RunExporterPluginResponse {
            outcome: ExportPluginOutcomeDto {
                plugin_id: outcome.plugin_id,
                mode: outcome.mode,
                file_name: safe_file_name,
                output_path: outcome.output_path,
                bytes_written: outcome.bytes_written,
                stdout_tail: outcome.stdout_tail,
            },
        })
    }
}

fn default_exporter_filename(
    project_id: &str,
    plugin_id: &str,
    manifest: &RigPluginManifest,
) -> String {
    if manifest.command.is_some() {
        return format!("{project_id}-{plugin_id}.out");
    }
    let mode = manifest
        .config
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("soulrig_json");
    match mode {
        "inochi_json" | "soulrig_json" => format!("{project_id}-{plugin_id}.json"),
        "soulrig_binary" => format!("{project_id}-{plugin_id}.soulrig"),
        "soulrig_dir" => format!("{project_id}-{plugin_id}-dir"),
        _ => format!("{project_id}-{plugin_id}.out"),
    }
}

fn apply_layer_update(
    doc: &mut SoulRigDocument,
    layer_id: &str,
    req: UpdateLayerRequest,
) -> Result<(), RigServiceError> {
    let layer_idx = doc.layers.iter().position(|l| l.id == layer_id);
    let mesh_idx = doc.meshes.iter().position(|m| m.id == layer_id);
    if layer_idx.is_none() && mesh_idx.is_none() {
        return Err(RigServiceError::NotFound(format!(
            "找不到图层 '{layer_id}'"
        )));
    }

    if let Some(op) = req.opacity {
        if !op.is_finite() {
            return Err(RigServiceError::InvalidRequest(
                "opacity 必须是 0.0..=1.0 的有限数字".to_owned(),
            ));
        }
    }

    let validated_masks = match req.mask_meshes {
        Some(list) => {
            if list.len() > 32 {
                return Err(RigServiceError::InvalidRequest(
                    "maskMeshes 最多包含 32 项".to_owned(),
                ));
            }
            let mut out = Vec::with_capacity(list.len());
            for m in list {
                let safe = validate_identifier(&m, "maskMeshId")
                    .map_err(RigServiceError::InvalidRequest)?;
                out.push(safe);
            }
            Some(out)
        }
        None => None,
    };

    let current_sem = mesh_idx
        .map(|i| doc.meshes[i].semantic)
        .or_else(|| layer_idx.map(|i| doc.layers[i].semantic))
        .unwrap_or(SemanticPart::Unknown);

    let next_sem = match (req.semantic.as_deref(), req.side.as_deref()) {
        (Some(sem_raw), Some(side_raw)) => {
            let parsed = parse_semantic_part(sem_raw)?;
            let side = parse_body_side(side_raw)?;
            Some(parsed.with_side(side))
        }
        (Some(sem_raw), None) => Some(parse_semantic_part(sem_raw)?),
        (None, Some(side_raw)) => {
            let side = parse_body_side(side_raw)?;
            Some(current_sem.with_side(side))
        }
        (None, None) => None,
    };

    let clamped_opacity = req.opacity.map(|op| op.clamp(0.0, 1.0));

    if let Some(li) = layer_idx {
        let layer = &mut doc.layers[li];
        if let Some(sem) = next_sem {
            layer.semantic = sem;
            layer.confidence = 1.0;
        }
        if let Some(v) = req.visible {
            layer.visible = v;
        }
        if let Some(op) = clamped_opacity {
            layer.opacity = op;
        }
    }

    if let Some(mi) = mesh_idx {
        let resolved_parent = next_sem.map(|sem| {
            let candidate = select_parent_deformer_for_semantic(sem);
            if doc.deformers.iter().any(|d| d.id == candidate) {
                candidate.to_owned()
            } else {
                "def_body_breath".to_owned()
            }
        });
        let mesh = &mut doc.meshes[mi];
        if let Some(sem) = next_sem {
            mesh.semantic = sem;
            mesh.parent_deformer_id = resolved_parent;
            mesh.render_group_id = Some(select_render_group_for_semantic(sem).to_owned());
        }
        if let Some(v) = req.visible {
            mesh.visible = v;
        }
        if let Some(op) = clamped_opacity {
            mesh.opacity = op;
        }
        if let Some(order) = req.draw_order {
            mesh.draw_order = order;
        }
        if let Some(masks) = validated_masks {
            mesh.mask_meshes = masks;
        }
        if let Some(inv) = req.invert_mask {
            mesh.invert_mask = inv;
        }
    }

    Ok(())
}

/// 将当前 `SoulRigDocument` 转换为可无损写出的标准 `PsdDocument`。
fn build_psd_from_document(
    doc: &SoulRigDocument,
    source_psd_bytes: Option<&[u8]>,
) -> Result<PsdDocument, RigServiceError> {
    if let Some(bytes) = source_psd_bytes {
        let mut psd = read_psd(bytes)?;
        let mut indexed: Vec<(i32, usize, PsdLayer)> = psd
            .layers
            .drain(..)
            .enumerate()
            .map(|(idx, mut layer)| {
                let layer_id = doc
                    .layers
                    .get(idx)
                    .map(|l| l.id.clone())
                    .unwrap_or_else(|| format!("mesh_{:02}", idx + 1));
                let mesh = doc.mesh_by_id(&layer_id);
                let lmeta = doc.layers.iter().find(|l| l.id == layer_id);
                if let Some(m) = mesh {
                    layer.visible = m.visible;
                    layer.opacity = (m.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    layer.blend_mode = m.blend_mode;
                    layer.raw_blend_key = psd_key_from_blend_mode(m.blend_mode);
                } else if let Some(lm) = lmeta {
                    layer.visible = lm.visible;
                    layer.opacity = (lm.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                    layer.blend_mode = lm.blend_mode;
                    layer.raw_blend_key = psd_key_from_blend_mode(lm.blend_mode);
                }
                let order = mesh
                    .map(|m| m.draw_order)
                    .unwrap_or_else(|| (idx as i32 + 1) * 10);
                (order, idx, layer)
            })
            .collect();
        indexed.sort_by_key(|(order, idx, _)| (*order, *idx));
        psd.layers = indexed.into_iter().map(|(_, _, l)| l).collect();
        return Ok(psd);
    }

    let mut layers = Vec::with_capacity(doc.meshes.len());
    let mut sorted_meshes = doc.meshes.clone();
    sorted_meshes.sort_by_key(|m| m.draw_order);
    for (idx, mesh) in sorted_meshes.iter().enumerate() {
        let Some(tex) = doc.texture_by_id(&mesh.texture_id) else {
            continue;
        };
        if tex.png_bytes.is_empty() {
            continue;
        }
        let pm = PremulTexture::from_png_bytes(&tex.png_bytes)?;
        let mut rgba = vec![0u8; pm.width * pm.height * 4];
        for (i, px) in pm.pixels.iter().enumerate() {
            let a = px[3].clamp(0.0, 1.0);
            if a > 1e-5 {
                rgba[i * 4] = ((px[0] / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 1] = ((px[1] / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 2] = ((px[2] / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i * 4 + 3] = (a * 255.0 + 0.5) as u8;
            }
        }
        let lmeta = doc.layers.iter().find(|l| l.id == mesh.id);
        let (left, top, folder_path, clipping, source_id) = match lmeta {
            Some(lm) => (
                lm.bounds[0],
                lm.bounds[1],
                lm.folder_path.clone(),
                lm.clipping,
                lm.source_layer_id,
            ),
            None => (0, 0, Vec::new(), false, Some((idx + 1) as u32)),
        };
        layers.push(PsdLayer {
            name: mesh.name.clone(),
            folder_path,
            left,
            top,
            width: pm.width as u32,
            height: pm.height as u32,
            opacity: (mesh.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            visible: mesh.visible,
            clipping,
            blend_mode: mesh.blend_mode,
            raw_blend_key: psd_key_from_blend_mode(mesh.blend_mode),
            layer_id: source_id,
            rgba,
        });
    }
    Ok(PsdDocument {
        width: doc.canvas.width,
        height: doc.canvas.height,
        layers,
    })
}

// ============================================================================
// Route State 与复用内部操作（HTTP 路由 & MCP 共享）
// ============================================================================

#[derive(Clone)]
pub struct RigRouteState {
    pub core: Arc<StudioCore>,
    pub rig: Arc<RigService>,
    pub video: Option<Arc<VideoService>>,
    pub activity: Arc<AgentActivityLog>,
}

#[derive(Clone)]
struct RigRouterInnerState {
    inner: RigRouteState,
    source: &'static str,
}

fn request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        .unwrap_or_else(Uuid::new_v4)
}

fn success<T: Serialize>(id: Uuid, data: T) -> Json<SuccessEnvelope<T>> {
    Json(SuccessEnvelope {
        request_id: id,
        status: "succeeded".into(),
        data,
    })
}

fn parse_optional_json<T: Default + for<'de> Deserialize<'de>>(
    body: &[u8],
    id: Uuid,
) -> Result<T, HttpApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|err| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            format!("请求 JSON 格式不合法：{err}"),
            false,
        )
    })
}

fn safe_disposition_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(120)
        .collect();
    if cleaned.is_empty() {
        "soulrig-export.bin".to_owned()
    } else {
        cleaned
    }
}

pub(crate) async fn create_demo_inner(
    rig: Arc<RigService>,
    req: CreateDemoRequest,
    id: Uuid,
) -> Result<RigProjectDetail, HttpApiError> {
    tokio::task::spawn_blocking(move || rig.create_demo(req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "创建演示绑定工程工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id))
}

pub(crate) async fn import_psd_inner(
    rig: Arc<RigService>,
    req: ImportPsdRequest,
    id: Uuid,
) -> Result<RigProjectDetail, HttpApiError> {
    let permit = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rig.import_psd(req)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "导入 PSD 自动绑定工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestedDecomposeMode {
    TurnaroundV5,
    IndustrialV4,
    IndustrialV3,
    HybridCloud,
    LocalFast,
}

fn is_industrial_v4_plugin(id: &str, config: &serde_json::Value) -> bool {
    let id_low = id.trim().to_ascii_lowercase();
    if id_low == "soulrig-industrial-v4" || id_low == "seethrough-industrial-v4" {
        return true;
    }
    if let Some(eng) = config.get("industrial_engine").and_then(|v| v.as_str()) {
        if matches!(
            eng.trim().to_ascii_lowercase().as_str(),
            "soulrig_v4" | "seethrough_cloud_v4" | "industrial_v4"
        ) {
            return true;
        }
    }
    if config
        .get("default_mode")
        .and_then(|v| v.as_str())
        .is_some_and(|m| m.eq_ignore_ascii_case("industrial_v4"))
    {
        return true;
    }
    if config
        .get("decomposer_script_v4")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    config
        .get("decomposer_script")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.to_ascii_lowercase().contains("soulrig_v4_industrial_decomposer.py"))
}

fn step_motion_frame_for_gif(
    doc: &SoulRigDocument,
    player: &mut MotionPlayer,
    behavior: &mut BehaviorEngine,
    physics: &mut PhysicsSolver,
    params: &mut HashMap<String, f32>,
    dt: f32,
) {
    let drives_eye_l = player.drives_param(PARAM_EYE_L_OPEN);
    let drives_eye_r = player.drives_param(PARAM_EYE_R_OPEN);
    if !drives_eye_l {
        params.insert(PARAM_EYE_L_OPEN.into(), 1.0);
    }
    if !drives_eye_r {
        params.insert(PARAM_EYE_R_OPEN.into(), 1.0);
    }

    player.update(doc, params, dt);

    let saved_eye_l = if drives_eye_l {
        params.get(PARAM_EYE_L_OPEN).copied()
    } else {
        None
    };
    let saved_eye_r = if drives_eye_r {
        params.get(PARAM_EYE_R_OPEN).copied()
    } else {
        None
    };

    behavior.update(doc, params, dt);

    if let Some(v) = saved_eye_l {
        params.insert(PARAM_EYE_L_OPEN.into(), v);
    }
    if let Some(v) = saved_eye_r {
        params.insert(PARAM_EYE_R_OPEN.into(), v);
    }

    physics.step(doc, params, dt);
}

fn render_motion_clips_gif_with_ambient(
    doc: &SoulRigDocument,
    clips: &[MotionClip],
    width: u32,
    height: u32,
    fps: u16,
    ambient: AmbientLightConfig,
) -> Result<Vec<u8>, RigServiceError> {
    if clips.is_empty() {
        return Err(RigServiceError::InvalidRequest(
            "至少需要一条 MotionClip 用于渲染 GIF".to_owned(),
        ));
    }
    let fps_clamped = fps.clamp(5, 30);
    let delay_ms = (1000u32 / fps_clamped as u32).max(20);
    let dt = 1.0 / fps_clamped as f32;

    let raster = CpuRasterizer::from_document(doc)?;
    let mut params = doc.default_param_map();
    let mut physics = PhysicsSolver::from_document(doc);
    let mut behavior_cfg = doc.behavior.clone();
    behavior_cfg.gaze_follow_enabled = false;
    let seed = if clips.len() == 1 {
        0x50A1_2026_0001
    } else {
        0x50A1_2026_0002
    };
    let mut behavior = BehaviorEngine::new(behavior_cfg, seed);
    let mut player = MotionPlayer::new();
    let bg = Some([244u8, 246, 252, 255]);

    let mut frames: Vec<Vec<u8>> = Vec::new();
    if clips.len() == 1 {
        let clip = &clips[0];
        let dur = if clip.duration_sec.is_finite() {
            clip.duration_sec.clamp(0.4, 15.0)
        } else {
            2.5
        };
        let frame_count = ((dur * fps_clamped as f32).round() as usize).clamp(4, 240);
        if clip.looping {
            physics.set_wind(0.12, 0.0);
        }
        let fade_in = if clip.looping { 0.0 } else { 0.12 };
        player.play(clip.clone(), fade_in);
        player.update(doc, &mut params, 0.0);
        physics.stabilize(doc, &mut params);
        if clip.looping {
            let warmup_frames = (fps_clamped as usize / 2).clamp(4, 16);
            for _ in 0..warmup_frames {
                step_motion_frame_for_gif(
                    doc,
                    &mut player,
                    &mut behavior,
                    &mut physics,
                    &mut params,
                    dt,
                );
            }
        }
        frames.reserve(frame_count);
        for f_idx in 0..frame_count {
            if f_idx > 0 {
                step_motion_frame_for_gif(
                    doc,
                    &mut player,
                    &mut behavior,
                    &mut physics,
                    &mut params,
                    dt,
                );
            }
            let evaluated =
                RigRuntime::evaluate_with_params(doc, &params, physics.debug_chains(doc));
            let rgba =
                raster.render_rgba_with_ambient(doc, &evaluated, width, height, bg, ambient)?;
            frames.push(rgba);
        }
    } else {
        physics.stabilize(doc, &mut params);
        let max_total_frames = 480usize;
        for (ci, clip) in clips.iter().enumerate() {
            if frames.len() >= max_total_frames {
                break;
            }
            let fade_in = if ci == 0 { 0.10 } else { 0.22 };
            player.play(clip.clone(), fade_in);
            let dur = if clip.duration_sec.is_finite() {
                clip.duration_sec.clamp(0.4, 12.0)
            } else {
                2.5
            };
            let clip_frames = ((dur * fps_clamped as f32).round() as usize)
                .clamp(4, 180)
                .min(max_total_frames - frames.len());
            for _ in 0..clip_frames {
                step_motion_frame_for_gif(
                    doc,
                    &mut player,
                    &mut behavior,
                    &mut physics,
                    &mut params,
                    dt,
                );
                let evaluated =
                    RigRuntime::evaluate_with_params(doc, &params, physics.debug_chains(doc));
                let rgba =
                    raster.render_rgba_with_ambient(doc, &evaluated, width, height, bg, ambient)?;
                frames.push(rgba);
            }
        }
    }

    studio_core::encode_rgba_gif(&frames, width, height, delay_ms)
        .map_err(RigServiceError::Internal)
}

struct DecomposePluginSnapshot {
    host: RigPluginHost,
    preset_id: Option<String>,
    #[allow(dead_code)]
    decomposer_plugin_id: Option<String>,
    plugin_dir: Option<PathBuf>,
    is_v4_plugin: bool,
    default_mode: RequestedDecomposeMode,
    default_max_dim: u32,
    has_explicit_max_dim: bool,
    min_align_ncc: f32,
    cloud_slots: Vec<String>,
    plate_prompt_overrides: HashMap<String, String>,
    python_executable: Option<String>,
    decomposer_script: Option<String>,
    decomposer_script_v4: Option<String>,
    sam_checkpoint: Option<String>,
}

#[derive(Debug, Clone)]
struct CloudEditTarget {
    profile_id: String,
    model: String,
    supports_png: bool,
}

#[derive(Debug, Clone)]
struct SeeThroughToolchain {
    python: PathBuf,
    script: PathBuf,
    checkpoint: PathBuf,
}

struct TempDirGuard {
    path: PathBuf,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn parse_decompose_mode_str(raw: &str) -> Result<RequestedDecomposeMode, RigServiceError> {
    let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
    match norm.as_str() {
        "turnaround_v5" | "turnaround" | "multiview_v5" | "v5" => {
            Ok(RequestedDecomposeMode::TurnaroundV5)
        }
        "industrial_v4" | "soulrig_v4" | "v4" => Ok(RequestedDecomposeMode::IndustrialV4),
        "industrial_v3" | "industrial" | "v3" => Ok(RequestedDecomposeMode::IndustrialV3),
        "hybrid_cloud" | "hybrid" => Ok(RequestedDecomposeMode::HybridCloud),
        "local_fast" | "local" => Ok(RequestedDecomposeMode::LocalFast),
        other => Err(RigServiceError::InvalidRequest(format!(
            "不支持的拆层模式 '{other}'（允许 turnaround_v5 / industrial_v4 / industrial_v3 / hybrid_cloud / local_fast）"
        ))),
    }
}

fn decompose_mode_slug(mode: DecomposeMode) -> &'static str {
    match mode {
        DecomposeMode::IndustrialV3 => "industrial_v3",
        DecomposeMode::HybridCloud => "hybrid_cloud",
        DecomposeMode::LocalFast => "local_fast",
    }
}

fn path_contains_parent_dir(raw: &str) -> bool {
    Path::new(raw)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        || raw.split(['/', '\\']).any(|seg| seg == "..")
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        vec![format!("{name}.exe"), name.to_owned()]
    } else {
        vec![name.to_owned()]
    };
    for dir in std::env::split_paths(&path_var) {
        for cand in &candidates {
            let full = dir.join(cand);
            if let Ok(meta) = fs::symlink_metadata(&full) {
                if !meta.file_type().is_symlink() && meta.is_file() {
                    return Some(full);
                }
            }
        }
    }
    None
}

fn validate_python_executable(candidate: &str) -> Result<PathBuf, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("Python 可执行文件路径为空或含非法控制字符".to_owned());
    }
    if path_contains_parent_dir(trimmed) {
        return Err(format!(
            "出于安全边界，Python 可执行文件路径不允许包含 '..'：'{trimmed}'"
        ));
    }
    let p = Path::new(trimmed);
    let input_file_name = p
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("Python 可执行文件路径缺少合法文件名：'{trimmed}'"))?;
    if !is_allowed_python_filename(input_file_name) {
        return Err(format!(
            "出于安全边界，拒绝非白名单可执行文件 '{input_file_name}'（仅允许 python/python3/python3.<digits>）"
        ));
    }

    let resolved = if p.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        p.to_path_buf()
    } else {
        find_executable_in_path(trimmed)
            .ok_or_else(|| format!("在 PATH 中未找到合法 Python 可执行文件 '{trimmed}'"))?
    };

    let sym_meta = fs::symlink_metadata(&resolved)
        .map_err(|_| format!("找不到 Python 可执行文件 '{}'", resolved.display()))?;
    if sym_meta.file_type().is_symlink() {
        return Err(format!(
            "出于安全边界，拒绝使用符号链接作为 Python 可执行文件：'{}'",
            resolved.display()
        ));
    }
    if !sym_meta.is_file() {
        return Err(format!(
            "Python 可执行文件路径 '{}' 不是常规文件",
            resolved.display()
        ));
    }

    let canon = fs::canonicalize(&resolved).map_err(|e| {
        format!(
            "规范化 Python 可执行文件路径 '{}' 失败：{e}",
            resolved.display()
        )
    })?;
    if !canon.is_file() {
        return Err(format!(
            "Python 真实目标 '{}' 不是常规文件",
            canon.display()
        ));
    }
    let real_file_name = canon
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("Python 真实路径 '{}' 缺少合法文件名", canon.display()))?;
    if !is_allowed_python_filename(real_file_name) {
        return Err(format!(
            "出于安全边界，Python 真实目标文件名 '{real_file_name}' 不在 Python 白名单内"
        ));
    }

    Ok(canon)
}

fn validate_regular_tool_file(
    candidate: &str,
    label: &str,
    required_ext: Option<&str>,
) -> Result<PathBuf, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!("{label} 路径为空或含非法控制字符"));
    }
    if path_contains_parent_dir(trimmed) {
        return Err(format!("{label} 路径不允许包含 '..'：'{trimmed}'"));
    }
    let p = Path::new(trimmed);
    let sym_meta =
        fs::symlink_metadata(p).map_err(|_| format!("找不到 {label} 文件 '{trimmed}'"))?;
    if sym_meta.file_type().is_symlink() {
        return Err(format!("出于安全边界，拒绝符号链接 {label} 路径 '{trimmed}'"));
    }
    if !sym_meta.is_file() {
        return Err(format!("{label} 路径 '{trimmed}' 不是常规文件"));
    }
    let canon = fs::canonicalize(p)
        .map_err(|e| format!("规范化 {label} 路径 '{trimmed}' 失败：{e}"))?;
    if !canon.is_file() {
        return Err(format!("{label} 真实目标 '{}' 不是常规文件", canon.display()));
    }
    if let Some(ext_req) = required_ext {
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        let real_ext = canon.extension().and_then(|s| s.to_str()).unwrap_or("");
        if !ext.eq_ignore_ascii_case(ext_req) || !real_ext.eq_ignore_ascii_case(ext_req) {
            return Err(format!("{label} 文件 '{trimmed}' 扩展名必须为 .{ext_req}"));
        }
    }
    Ok(canon)
}

fn discover_v4_decomposer_script(
    plugin_snap: &DecomposePluginSnapshot,
    env_v3_script: Option<&str>,
) -> Option<String> {
    const V4_SCRIPT_NAME: &str = "soulrig_v4_industrial_decomposer.py";
    let mut probe_dirs: Vec<PathBuf> = Vec::new();
    if let Some(pdir) = plugin_snap.plugin_dir.as_ref() {
        probe_dirs.push(pdir.clone());
        probe_dirs.push(pdir.join("scripts"));
        if let Some(parent) = pdir.parent() {
            probe_dirs.push(parent.to_path_buf());
        }
    }
    for loaded in plugin_snap.host.list() {
        if loaded.manifest.enabled {
            probe_dirs.push(loaded.plugin_dir.clone());
            probe_dirs.push(loaded.plugin_dir.join("scripts"));
            if let Some(v3_s) = loaded
                .manifest
                .config
                .get("decomposer_script")
                .and_then(|v| v.as_str())
            {
                if let Some(parent) = Path::new(v3_s).parent() {
                    probe_dirs.push(parent.to_path_buf());
                }
            }
        }
    }
    probe_dirs.push(plugin_snap.host.plugins_dir().to_path_buf());
    if let Some(v3_raw) = env_v3_script.or(plugin_snap.decomposer_script.as_deref()) {
        if let Some(parent) = Path::new(v3_raw).parent() {
            probe_dirs.push(parent.to_path_buf());
        }
    }
    for dir in probe_dirs {
        let cand = dir.join(V4_SCRIPT_NAME);
        if let Ok(meta) = fs::symlink_metadata(&cand) {
            if !meta.file_type().is_symlink() && meta.is_file() {
                return Some(cand.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn resolve_seethrough_toolchain(
    plugin_snap: &DecomposePluginSnapshot,
    is_v4: bool,
) -> Result<SeeThroughToolchain, String> {
    let env_nonempty = |key: &str| {
        std::env::var(key)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };

    let python = if let Some(env_py) = env_nonempty("SEETHROUGH_PYTHON") {
        validate_python_executable(&env_py)?
    } else if let Some(cfg_py) = plugin_snap.python_executable.as_deref() {
        validate_python_executable(cfg_py)?
    } else if let Ok(py) = validate_python_executable("python") {
        py
    } else {
        validate_python_executable("python3").map_err(|_| {
            "未找到本机 See-through Python（请设置 SEETHROUGH_PYTHON 或在插件 config.python_executable 中指定）"
                .to_owned()
        })?
    };

    let script_raw = if is_v4 {
        let env_v3 = env_nonempty("SEETHROUGH_DECOMPOSER_SCRIPT");
        env_nonempty("SOULRIG_V4_DECOMPOSER_SCRIPT")
            .or_else(|| plugin_snap.decomposer_script_v4.clone())
            .or_else(|| {
                if plugin_snap.is_v4_plugin {
                    plugin_snap.decomposer_script.clone()
                } else {
                    None
                }
            })
            .or_else(|| discover_v4_decomposer_script(plugin_snap, env_v3.as_deref()))
            .ok_or_else(|| {
                "未配置 SoulRig v4 拆件脚本路径（soulrig_v4_industrial_decomposer.py，请设置 SOULRIG_V4_DECOMPOSER_SCRIPT 或在插件 config.decomposer_script_v4 中指定）"
                    .to_owned()
            })?
    } else {
        env_nonempty("SEETHROUGH_DECOMPOSER_SCRIPT")
            .or_else(|| plugin_snap.decomposer_script.clone())
            .ok_or_else(|| {
                "未配置 See-through 拆件脚本路径（请设置 SEETHROUGH_DECOMPOSER_SCRIPT 或在插件 config.decomposer_script 中指定）"
                    .to_owned()
            })?
    };
    let script_label = if is_v4 {
        "SoulRig v4 工业拆件脚本"
    } else {
        "See-through 拆件脚本"
    };
    let script = validate_regular_tool_file(&script_raw, script_label, Some("py"))?;

    let ckpt_raw = env_nonempty("SEETHROUGH_CHECKPOINT")
        .or_else(|| plugin_snap.sam_checkpoint.clone())
        .ok_or_else(|| {
            "未配置 See-through SAM 权重路径（请设置 SEETHROUGH_CHECKPOINT 或在插件 config.sam_checkpoint 中指定）"
                .to_owned()
        })?;
    let checkpoint = validate_regular_tool_file(&ckpt_raw, "See-through SAM 权重", None)?;

    Ok(SeeThroughToolchain {
        python,
        script,
        checkpoint,
    })
}

fn spawn_pipe_drainer<R: Read + Send + 'static>(
    mut reader: R,
    cap: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if captured.len() < cap {
                        let remain = cap - captured.len();
                        captured.extend_from_slice(&buf[..n.min(remain)]);
                    }
                }
                Err(_) => break,
            }
        }
        captured
    })
}

fn run_seethrough_industrial_decomposer(
    toolchain: &SeeThroughToolchain,
    plates_dir: &Path,
    out_layers_dir: &Path,
) -> Result<String, String> {
    let mut cmd = Command::new(&toolchain.python);
    cmd.arg(&toolchain.script)
        .arg("--plates-dir")
        .arg(plates_dir)
        .arg("--out-dir")
        .arg(out_layers_dir)
        .arg("--ckpt")
        .arg(&toolchain.checkpoint)
        .env_remove("PYTHONSTARTUP")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONUSERBASE")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "启动本机 See-through 拆件进程 '{}' 失败：{e}",
            toolchain.python.display()
        )
    })?;

    let stdout_handle = child
        .stdout
        .take()
        .map(|p| spawn_pipe_drainer(p, INDUSTRIAL_V3_MAX_PIPE_BYTES));
    let stderr_handle = child
        .stderr
        .take()
        .map(|p| spawn_pipe_drainer(p, INDUSTRIAL_V3_MAX_PIPE_BYTES));

    let timeout = Duration::from_secs(INDUSTRIAL_V3_PYTHON_TIMEOUT_SECS);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(h) = stdout_handle {
                        let _ = h.join();
                    }
                    if let Some(h) = stderr_handle {
                        let _ = h.join();
                    }
                    return Err(format!(
                        "本机 See-through 拆件进程执行超时（>{INDUSTRIAL_V3_PYTHON_TIMEOUT_SECS}s）"
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdout_handle {
                    let _ = h.join();
                }
                if let Some(h) = stderr_handle {
                    let _ = h.join();
                }
                return Err(format!("等待本机 See-through 拆件进程失败：{e}"));
            }
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let stdout_s = String::from_utf8_lossy(&stdout_bytes);
    let stderr_s = String::from_utf8_lossy(&stderr_bytes);

    if !status.success() {
        let diag = if !stderr_s.trim().is_empty() {
            sanitize_cloud_warning_text(&stderr_s)
        } else {
            sanitize_cloud_warning_text(&stdout_s)
        };
        return Err(format!(
            "See-through 拆件进程退出码 {:?}：{diag}",
            status.code()
        ));
    }

    let manifest_path = out_layers_dir.join("layers_manifest.json");
    if !manifest_path.is_file() {
        return Err("See-through 拆件完成但未生成 layers_manifest.json".to_owned());
    }

    Ok(stdout_s.into_owned())
}

fn parse_industrial_manifest_aux_reports(
    out_layers_dir: &Path,
    source_tag: &str,
) -> Vec<AuxiliaryAlignReportDto> {
    let raw = match fs::read(out_layers_dir.join("layers_manifest.json")) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let val: serde_json::Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let aligns = val.get("alignments");

    let f32_at = |obj: Option<&serde_json::Value>, key: &str, def: f32| -> f32 {
        obj.and_then(|o| o.get(key))
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite())
            .map(|v| v as f32)
            .unwrap_or(def)
    };

    let back_obj = aligns.and_then(|a| a.get("hair_back"));
    let front_obj = aligns.and_then(|a| a.get("front_side_hair"));
    let head_ecc = f32_at(aligns, "head_clean_ecc", 1.0);
    let torso_ecc = f32_at(aligns, "torso_clean_ecc", 1.0);
    let bald_face_ecc = f32_at(aligns, "bald_face_ecc", torso_ecc);
    let sclera_ecc = f32_at(aligns, "sclera_openmouth_ecc", 1.0);

    vec![
        AuxiliaryAlignReportDto {
            slot: "hair_back_complete".to_owned(),
            source: source_tag.to_owned(),
            dx: f32_at(back_obj, "tx", 0.0),
            dy: f32_at(back_obj, "ty", 0.0),
            scale: f32_at(back_obj, "sx", 1.0),
            ncc_score: f32_at(back_obj, "score", 0.85),
            note: "See-through SAM + 后发轮廓多尺度锚点配准".to_owned(),
        },
        AuxiliaryAlignReportDto {
            slot: "head_clean_base".to_owned(),
            source: source_tag.to_owned(),
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            ncc_score: head_ecc,
            note: format!("全图 ECC 配准={head_ecc:.4}"),
        },
        AuxiliaryAlignReportDto {
            slot: "torso_armless_clean".to_owned(),
            source: source_tag.to_owned(),
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            ncc_score: bald_face_ecc.max(torso_ecc),
            note: format!("躯干 ECC={torso_ecc:.4} / 净脸 ROI={bald_face_ecc:.4}"),
        },
        AuxiliaryAlignReportDto {
            slot: "sclera_openmouth".to_owned(),
            source: source_tag.to_owned(),
            dx: 0.0,
            dy: 0.0,
            scale: 1.0,
            ncc_score: sclera_ecc,
            note: format!("眼白张口像素锁定 ECC={sclera_ecc:.4}"),
        },
        AuxiliaryAlignReportDto {
            slot: "front_side_hair".to_owned(),
            source: source_tag.to_owned(),
            dx: f32_at(front_obj, "tx", 0.0),
            dy: f32_at(front_obj, "ty", 0.0),
            scale: f32_at(front_obj, "sx", 1.0),
            ncc_score: f32_at(front_obj, "score", 0.85),
            note: "发冠+刘海尖+发饰三点解剖校准".to_owned(),
        },
    ]
}

fn model_capability_allows_sync_edit(cap: &studio_api::ModelCapability) -> bool {
    cap.edit_support && cap.edit_format != Some(CompatEditFormat::ModelscopeAsync)
}

fn model_capability_allows_png(cap: &studio_api::ModelCapability) -> bool {
    cap.output_formats.is_empty()
        || cap
            .output_formats
            .iter()
            .any(|fmt| fmt.eq_ignore_ascii_case("png"))
}

fn resolve_profile_edit_model(
    profile: &ProfileSummary,
    requested_model: Option<&str>,
) -> Option<(String, bool)> {
    // 智谱暂不支持图像编辑端点，主动排除避免必然失败
    if profile.provider.eq_ignore_ascii_case("zhipu") {
        return None;
    }
    if let Some(req_model) = requested_model.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(cap) = profile.models.get(req_model) {
            if model_capability_allows_sync_edit(cap) {
                return Some((req_model.to_owned(), model_capability_allows_png(cap)));
            }
            return None;
        }
        // 未在 models 能力表中显式声明但默认模型支持编辑时，放行用户指定模型名
        if let Some(default_cap) = profile.models.get(profile.model.trim()) {
            if model_capability_allows_sync_edit(default_cap) {
                return Some((
                    req_model.to_owned(),
                    model_capability_allows_png(default_cap),
                ));
            }
        }
        return None;
    }

    // 优先 gpt-image-2.6-sunburst
    for (name, cap) in &profile.models {
        if name.eq_ignore_ascii_case("gpt-image-2.6-sunburst")
            && model_capability_allows_sync_edit(cap)
        {
            return Some((name.clone(), model_capability_allows_png(cap)));
        }
    }
    for (name, cap) in &profile.models {
        if name.to_ascii_lowercase().contains("sunburst") && model_capability_allows_sync_edit(cap)
        {
            return Some((name.clone(), model_capability_allows_png(cap)));
        }
    }
    let default_model = profile.model.trim();
    if !default_model.is_empty() {
        if let Some(cap) = profile.models.get(default_model) {
            if model_capability_allows_sync_edit(cap) {
                return Some((default_model.to_owned(), model_capability_allows_png(cap)));
            }
        }
    }
    for (name, cap) in &profile.models {
        if model_capability_allows_sync_edit(cap) {
            return Some((name.clone(), model_capability_allows_png(cap)));
        }
    }
    None
}

fn select_cloud_edit_target(
    profiles: &[ProfileSummary],
    requested_profile_id: Option<&str>,
    requested_model: Option<&str>,
) -> (Option<CloudEditTarget>, Option<String>) {
    let req_pid = requested_profile_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let req_model = requested_model.map(str::trim).filter(|s| !s.is_empty());

    if let Some(pid) = req_pid {
        let Some(profile) = profiles.iter().find(|p| p.id == pid) else {
            return (
                None,
                Some(format!(
                    "指定的云端渠道「{pid}」不存在，已自动回退本地修复器"
                )),
            );
        };
        if !profile.credential_configured {
            return (
                None,
                Some(format!(
                    "指定的云端渠道「{pid}」尚未配置 API 密钥，已自动回退本地修复器"
                )),
            );
        }
        let Some((model, supports_png)) = resolve_profile_edit_model(profile, req_model) else {
            return (
                None,
                Some(format!(
                    "指定的云端渠道「{pid}」不支持同步图像编辑（editSupport=false），已自动回退本地修复器"
                )),
            );
        };
        return (
            Some(CloudEditTarget {
                profile_id: profile.id.clone(),
                model,
                supports_png,
            }),
            None,
        );
    }

    let mut candidates: Vec<(u8, usize, CloudEditTarget)> = Vec::new();
    for (idx, profile) in profiles.iter().enumerate() {
        if !profile.credential_configured {
            continue;
        }
        let Some((model, supports_png)) = resolve_profile_edit_model(profile, req_model) else {
            continue;
        };
        let id_low = profile.id.to_ascii_lowercase();
        let model_low = model.to_ascii_lowercase();
        let rank = if id_low == "gpt-image-2.6-sunburst" || model_low == "gpt-image-2.6-sunburst" {
            0u8
        } else if id_low.contains("sunburst") || model_low.contains("sunburst") {
            1u8
        } else {
            2u8
        };
        candidates.push((
            rank,
            idx,
            CloudEditTarget {
                profile_id: profile.id.clone(),
                model,
                supports_png,
            },
        ));
    }
    candidates.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    if let Some((_, _, chosen)) = candidates.into_iter().next() {
        return (Some(chosen), None);
    }

    (
        None,
        Some(
            "未检测到已配置密钥且支持图像编辑的云端渠道，已自动回退纯本地拆层修复器".to_owned(),
        ),
    )
}

async fn run_single_cloud_inpaint_slot(
    core: Arc<StudioCore>,
    target: CloudEditTarget,
    slot: String,
    prompt: String,
    source_png: Arc<Vec<u8>>,
    timeout_secs: u64,
) -> (String, Option<Vec<u8>>, Option<String>) {
    let req_id = Uuid::new_v4();
    let edit_request = ImageEditRequest {
        metadata: ImageEditMetadata {
            profile_id: target.profile_id.clone(),
            model: Some(target.model.clone()),
            prompt,
            size: None,
            quality: None,
            output_format: if target.supports_png {
                Some(OutputFormat::Png)
            } else {
                None
            },
            extra_body: None,
            request_id: Some(req_id),
        },
        images: vec![ImageInput {
            filename: "source.png".to_owned(),
            media_type: "image/png".to_owned(),
            bytes: (*source_png).clone(),
        }],
    };

    let run_res = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        core.run_ephemeral_image_edit(&edit_request),
    )
    .await;

    let bytes = match run_res {
        Err(_) => {
            return (
                slot.clone(),
                None,
                Some(format!(
                    "云端补全槽位「{slot}」执行超时（>{timeout_secs}s），已回退本地修复器"
                )),
            );
        }
        Ok(Err(err)) => {
            let safe_msg = sanitize_cloud_warning_text(&err.message);
            return (
                slot.clone(),
                None,
                Some(format!(
                    "云端补全槽位「{slot}」调用失败（{safe_msg}），已回退本地修复器"
                )),
            );
        }
        Ok(Ok((bytes, _media_type, _width, _height))) => bytes,
    };

    if bytes.is_empty() || bytes.len() > MAX_DECOMPOSE_IMAGE_BYTES {
        return (
            slot.clone(),
            None,
            Some(format!(
                "云端补全槽位「{slot}」产物为空或超过 24 MiB 安全上限，已回退本地修复器"
            )),
        );
    }
    if sniff_decompose_image_mime(&bytes).is_none() {
        return (
            slot.clone(),
            None,
            Some(format!(
                "云端补全槽位「{slot}」产物不是合法 PNG/JPEG/WebP 图像，已回退本地修复器"
            )),
        );
    }

    (slot, Some(bytes), None)
}

pub(crate) async fn decompose_image_inner(
    rig: Arc<RigService>,
    core: Arc<StudioCore>,
    req: DecomposeImageRequest,
    id: Uuid,
) -> Result<DecomposeImageResponse, HttpApiError> {
    // 1. 校验请求参数（不提前占重 CPU 并发槽位，避免在参数校验/网络等待期间饿死其他任务）
    let project_name = sanitize_project_name(req.name.as_deref(), "SoulRig 单图拆层角色")
        .map_err(|err| map_rig_error(err, id))?;

    if let Some(ref model_raw) = req.model {
        let trimmed = model_raw.trim();
        if trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "model 参数不合法（不能超过 256 字符或含控制字符）",
                false,
            ));
        }
    }

    if let Some(dim) = req.target_max_dim {
        if !(256..=2048).contains(&dim) {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                format!("targetMaxDim={dim} 超出允许范围（必须为 256..=2048 像素）"),
                false,
            ));
        }
    }

    // 2. 校验并读取输入图像字节（imageBase64 与 { jobId, assetId } 严格二选一）
    let raw_b64 = req
        .image_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_job_id = req
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_asset_id = req
        .asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if raw_job_id.is_some() != raw_asset_id.is_some() {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "jobId 与 assetId 必须成对提供",
            false,
        ));
    }
    if raw_b64.is_some() && raw_job_id.is_some() {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "imageBase64 与图库 { jobId, assetId } 请二选一，不要同时传入",
            false,
        ));
    }

    let image_bytes: Vec<u8> = if let Some(b64) = raw_b64 {
        let decoded = base64_decode_bounded(b64, MAX_DECOMPOSE_IMAGE_BYTES).map_err(|err| {
            let service_err = match err {
                Base64DecodeError::TooLarge => {
                    RigServiceError::PayloadTooLarge("原图解码后超过 24 MiB 上限".to_owned())
                }
                Base64DecodeError::Invalid => {
                    RigServiceError::InvalidRequest("imageBase64 不是合法的 Base64 字符串".to_owned())
                }
            };
            map_rig_error(service_err, id)
        })?;
        if sniff_decompose_image_mime(&decoded).is_none() {
            return Err(HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "仅支持 PNG / JPEG / WebP 格式原图（按文件头魔数校验）",
                false,
            ));
        }
        decoded
    } else if let (Some(jid_str), Some(aid_str)) = (raw_job_id, raw_asset_id) {
        let job_uuid = Uuid::parse_str(jid_str).map_err(|_| {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "jobId 必须是合法 UUID",
                false,
            )
        })?;
        let asset_uuid = Uuid::parse_str(aid_str).map_err(|_| {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                "assetId 必须是合法 UUID",
                false,
            )
        })?;
        let located = core
            .image_asset_path(job_uuid, asset_uuid)
            .map_err(|err| {
                HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    format!("查询作品图库资产失败：{err}"),
                    false,
                )
            })?;
        let Some((asset_path, _)) = located else {
            return Err(HttpApiError::new(
                StatusCode::NOT_FOUND,
                id,
                ApiErrorCode::JobNotFound,
                format!("作品图库中找不到资产 {asset_uuid}"),
                false,
            ));
        };
        tokio::task::spawn_blocking(move || -> Result<Vec<u8>, RigServiceError> {
            let meta = fs::metadata(&asset_path)?;
            if meta.len() == 0 {
                return Err(RigServiceError::InvalidRequest("图库资产文件为空".to_owned()));
            }
            if meta.len() as usize > MAX_DECOMPOSE_IMAGE_BYTES {
                return Err(RigServiceError::PayloadTooLarge(
                    "图库原图超过 24 MiB 上限".to_owned(),
                ));
            }
            let bytes = fs::read(&asset_path)?;
            if bytes.is_empty() {
                return Err(RigServiceError::InvalidRequest("图库资产文件为空".to_owned()));
            }
            if bytes.len() > MAX_DECOMPOSE_IMAGE_BYTES {
                return Err(RigServiceError::PayloadTooLarge(
                    "图库原图超过 24 MiB 上限".to_owned(),
                ));
            }
            if sniff_decompose_image_mime(&bytes).is_none() {
                return Err(RigServiceError::InvalidRequest(
                    "图库资产不是 PNG / JPEG / WebP 图像，无法用于单图拆层".to_owned(),
                ));
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "读取图库资产工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id))?
    } else {
        return Err(HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            "请提供 imageBase64 或作品图库 { jobId, assetId }",
            false,
        ));
    };

    // 3. 解析请求模式并短时读锁快照插件配置与轻量 RigPluginHost 副本，零长锁争用
    let requested_mode = match req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(parse_decompose_mode_str(raw).map_err(|err| map_rig_error(err, id))?),
        None => None,
    };
    let plugin_snap = rig
        .snapshot_decompose_context(
            requested_mode,
            req.preset_id.as_deref(),
            req.decomposer_plugin_id.as_deref(),
        )
        .map_err(|err| map_rig_error(err, id))?;

    let mut req_mode = requested_mode.unwrap_or(plugin_snap.default_mode);
    let target_max_dim = match req.target_max_dim {
        Some(dim) => dim,
        None if plugin_snap.has_explicit_max_dim => plugin_snap.default_max_dim,
        None if matches!(req_mode, RequestedDecomposeMode::TurnaroundV5) => 1280,
        None if matches!(
            req_mode,
            RequestedDecomposeMode::IndustrialV4 | RequestedDecomposeMode::IndustrialV3
        ) =>
        {
            1536
        }
        None => plugin_snap.default_max_dim,
    };

    let mut warnings: Vec<String> = Vec::new();

    // 3A. SoulRig v5 三视图多视角融合 + 60–90 层纯本地自动拆层绑定管线
    if req_mode == RequestedDecomposeMode::TurnaroundV5 {
        let permit_v5 = rig
            .try_acquire_heavy_slot()
            .map_err(|err| map_rig_error(err, id))?;
        let host_snapshot = plugin_snap.host;
        let preset_id = plugin_snap.preset_id;
        let rig_for_blocking = rig.clone();

        return tokio::task::spawn_blocking(move || -> Result<DecomposeImageResponse, RigServiceError> {
            let _permit = permit_v5;
            let opts = TurnaroundBuildOptions {
                project_name,
                target_max_dim,
                preset_id,
                ..Default::default()
            };
            let output = decompose_turnaround_v5(&image_bytes, &opts, Some(&host_snapshot))?;

            let front_png = encode_rgba_png(&output.views.front)?;

            let cal = &output.report.side_calibration;
            let aux_reports = vec![
                AuxiliaryAlignReportDto {
                    slot: "turnaround_side_calibration".to_owned(),
                    source: "turnaround_v5_multiview".to_owned(),
                    dx: cal.nose_protrusion_px,
                    dy: cal.cat_ear_depth_offset_px,
                    scale: cal.proxy_head_shell.radii[2] / cal.proxy_head_shell.radii[0].max(1.0),
                    ncc_score: output.report.semantic_recognition_rate,
                    note: format!(
                        "侧面 3D 代理壳校准：rz={:.1}px, 鼻突={:.1}px, 猫耳厚={:.1}px, 尾弧深={:.1}px",
                        cal.proxy_head_shell.radii[2],
                        cal.nose_protrusion_px,
                        cal.cat_ear_thickness_px,
                        cal.tail_arc_depth_px
                    ),
                },
                AuxiliaryAlignReportDto {
                    slot: "turnaround_back_fusion".to_owned(),
                    source: "turnaround_v5_multiview".to_owned(),
                    dx: 0.0,
                    dy: 0.0,
                    scale: 1.0,
                    ncc_score: 1.0,
                    note: format!(
                        "背面真实融合：后发 {} px, 背面猫耳 {} px, 3段尾巴 {} px",
                        output.report.back_hair_coverage_px,
                        output.report.cat_ear_back_coverage_px,
                        output.report.tail_coverage_px
                    ),
                },
            ];

            let mut merged_warnings = warnings;
            merged_warnings.extend(output.report.warnings.clone());

            let report_dto = DecomposeReportDto {
                mode: "turnaround_v5".to_owned(),
                width: output.report.width,
                height: output.report.height,
                had_transparent_bg: output.report.split_metrics.had_native_alpha,
                layer_count: output.report.layer_count,
                cloud_profile_used: None,
                cloud_model_used: None,
                cloud_hits: 0,
                cloud_fallbacks: 0,
                aux_reports,
                warnings: merged_warnings,
            };

            rig_for_blocking.persist_decomposed_project(
                &output.rig_doc,
                &front_png,
                &output.psd_bytes,
                &report_dto,
            )?;

            Ok(DecomposeImageResponse {
                project: build_project_detail(&output.rig_doc),
                decompose_report: report_dto,
            })
        })
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "三视图 V5 自动拆层与绑定工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    }

    // 3B. SoulRig 工业拆层管线（支持 v4 60-80 层 + 球形关节 + 6 套独立手势，与 v3 31 层并存）
    //     任一前置依赖（脚本 / SAM 权重 / Python / 云端编辑渠道）缺失或执行失败时，记录清晰诊断并无缝降级为 hybrid_cloud！
    if matches!(
        req_mode,
        RequestedDecomposeMode::IndustrialV4 | RequestedDecomposeMode::IndustrialV3
    ) {
        let is_v4 = req_mode == RequestedDecomposeMode::IndustrialV4;
        let industrial_mode_slug = if is_v4 {
            "industrial_v4"
        } else {
            "industrial_v3"
        };
        let industrial_source_tag = if is_v4 {
            "industrial_v4_aligned"
        } else {
            "industrial_v3_aligned"
        };
        let mut fallback_reason: Option<String> = None;

        let toolchain_opt = match resolve_seethrough_toolchain(&plugin_snap, is_v4) {
            Ok(tc) => Some(tc),
            Err(reason) => {
                fallback_reason = Some(reason);
                None
            }
        };

        let target_opt = if toolchain_opt.is_some() {
            match core.profiles() {
                Err(err) => {
                    let safe_msg = sanitize_cloud_warning_text(&err.to_string());
                    fallback_reason = Some(format!("读取云端渠道列表失败（{safe_msg}）"));
                    None
                }
                Ok(profiles) => {
                    let (chosen, select_warn) = select_cloud_edit_target(
                        &profiles,
                        req.profile_id.as_deref(),
                        req.model.as_deref(),
                    );
                    if chosen.is_none() {
                        fallback_reason = select_warn.or_else(|| {
                            Some("未检测到已配置密钥且支持同步图像编辑的云端渠道".to_owned())
                        });
                    }
                    chosen
                }
            }
        } else {
            None
        };

        if let (Some(toolchain), Some(target)) = (toolchain_opt, target_opt) {
            // Stage 1 (Industrial)：准备标准化白底主图 00_master.png（短持 heavy_slots，跨网络前立即释放）
            let permit_ind_s1 = rig
                .try_acquire_heavy_slot()
                .map_err(|err| map_rig_error(err, id))?;
            let img_for_master = image_bytes.clone();
            let (master_png, master_w, master_h, orig_had_transparent_bg) =
                tokio::task::spawn_blocking(move || {
                    let _permit = permit_ind_s1;
                    prepare_industrial_master_png(&img_for_master, target_max_dim)
                })
                .await
                .map_err(|_| {
                    HttpApiError::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        id,
                        ApiErrorCode::InternalError,
                        "工业拆件主图标准化工作线程异常",
                        false,
                    )
                })?
                .map_err(|err| map_rig_error(RigServiceError::from(err), id))?;

            if master_png.len() > 16 * 1024 * 1024 {
                fallback_reason = Some(
                    "工业主图 PNG 体积超过单张参考图 16 MiB 限制".to_owned(),
                );
            } else {
                // Stage 2 (Industrial)：限流并发（最多 3 路并行）生成 5 张遮挡完整底板（支持插件 prompt 覆盖）
                let plate_specs = build_industrial_v3_plate_prompts();
                let source_arc = Arc::new(master_png.clone());
                let plate_sem = Arc::new(Semaphore::new(INDUSTRIAL_V3_MAX_CONCURRENT_PLATES));

                let mut tasks = Vec::with_capacity(plate_specs.len());
                for spec in plate_specs {
                    let prompt = plugin_snap
                        .plate_prompt_overrides
                        .get(&spec.slot)
                        .cloned()
                        .unwrap_or(spec.prompt);
                    let core_c = core.clone();
                    let target_c = target.clone();
                    let src_c = source_arc.clone();
                    let sem_c = plate_sem.clone();
                    tasks.push(async move {
                        let _guard = sem_c.acquire_owned().await.ok();
                        let (slot, bytes_opt, warn_opt) = run_single_cloud_inpaint_slot(
                            core_c,
                            target_c,
                            spec.slot,
                            prompt,
                            src_c,
                            INDUSTRIAL_V3_PLATE_TIMEOUT_SECS,
                        )
                        .await;
                        (slot, spec.filename, bytes_opt, warn_opt)
                    });
                }

                let plate_results = join_all(tasks).await;
                let mut plates_map: Vec<(String, String, Vec<u8>)> = Vec::with_capacity(5);
                let mut plate_failures: Vec<String> = Vec::new();
                for (slot, filename, bytes_opt, warn_opt) in plate_results {
                    match bytes_opt {
                        Some(bytes) => plates_map.push((slot, filename, bytes)),
                        None => {
                            plate_failures.push(warn_opt.unwrap_or_else(|| {
                                format!("工业底板槽位「{slot}」未能生成有效图像")
                            }));
                        }
                    }
                }

                if !plate_failures.is_empty() || plates_map.len() < 5 {
                    fallback_reason = Some(format!(
                        "5 路工业底板生成不完整（成功 {}/5）：{}",
                        plates_map.len(),
                        plate_failures.join("；")
                    ));
                } else {
                    // Stage 3 (Industrial)：落盘隔离工作目录 -> 无 shell 直接 spawn 拆层 Python ->
                    // pack_industrial_layers_dir_to_psd -> AutoRig v4 (industrial_dual_mouth: true) -> 持久化
                    let permit_ind_s3 = rig
                        .try_acquire_heavy_slot()
                        .map_err(|err| map_rig_error(err, id))?;
                    let rig_for_ind = rig.clone();
                    let project_name_ind = project_name.clone();
                    let preset_id_ind = plugin_snap.preset_id.clone();
                    let host_ind = plugin_snap.host.clone();
                    let profile_used = target.profile_id.clone();
                    let model_used = target.model.clone();
                    let pre_warnings = warnings.clone();

                    let ind_res = tokio::task::spawn_blocking(
                        move || -> Result<DecomposeImageResponse, String> {
                            let _permit = permit_ind_s3;
                            let jobs_root = rig_for_ind.rigs_dir.join("_industrial_jobs");
                            reject_existing_symlink(&jobs_root)
                                .map_err(|e| format!("工业拆件临时根目录安全检查失败：{e}"))?;
                            let job_dir = jobs_root.join(Uuid::new_v4().simple().to_string());
                            fs::create_dir_all(&job_dir)
                                .map_err(|e| format!("创建工业拆件作业目录失败：{e}"))?;
                            let _cleanup = TempDirGuard {
                                path: job_dir.clone(),
                            };
                            let plates_dir = job_dir.join("plates");
                            let out_layers_dir = job_dir.join("out_layers");
                            fs::create_dir_all(&plates_dir)
                                .map_err(|e| format!("创建工业拆件工作目录失败：{e}"))?;
                            fs::create_dir_all(&out_layers_dir)
                                .map_err(|e| format!("创建工业拆件输出目录失败：{e}"))?;

                            fs::write(plates_dir.join("00_master.png"), &master_png)
                                .map_err(|e| format!("写入 00_master.png 失败：{e}"))?;
                            fs::write(plates_dir.join("00_master_v4.png"), &master_png)
                                .map_err(|e| format!("写入 00_master_v4.png 失败：{e}"))?;
                            for (_, fname, bytes) in &plates_map {
                                fs::write(plates_dir.join(fname), bytes)
                                    .map_err(|e| format!("写入底板 {fname} 失败：{e}"))?;
                            }

                            let _stdout = run_seethrough_industrial_decomposer(
                                &toolchain,
                                &plates_dir,
                                &out_layers_dir,
                            )?;

                            let aux_reports = parse_industrial_manifest_aux_reports(
                                &out_layers_dir,
                                industrial_source_tag,
                            );
                            let (psd_doc, psd_bytes) =
                                pack_industrial_layers_dir_to_psd(&out_layers_dir)
                                    .map_err(|e| format!("工业拆层打包标准 PSD 失败：{e}"))?;

                            let auto_opts = AutoRigOptions {
                                project_name: project_name_ind,
                                preset_id: preset_id_ind,
                                hide_mouth_interior_when_closed: true,
                                industrial_dual_mouth: true,
                                ..Default::default()
                            };
                            let rig_doc = auto_rig_from_layers(
                                &psd_doc.layers,
                                psd_doc.width,
                                psd_doc.height,
                                &auto_opts,
                                Some(&host_ind),
                            )
                            .map_err(|e| format!("SoulRig 工业自动绑定失败：{e}"))?;

                            let report_dto = DecomposeReportDto {
                                mode: industrial_mode_slug.to_owned(),
                                width: psd_doc.width.max(master_w),
                                height: psd_doc.height.max(master_h),
                                had_transparent_bg: orig_had_transparent_bg,
                                layer_count: psd_doc.layers.len(),
                                cloud_profile_used: Some(profile_used),
                                cloud_model_used: Some(model_used),
                                cloud_hits: aux_reports.len().max(5),
                                cloud_fallbacks: 0,
                                aux_reports,
                                warnings: pre_warnings,
                            };

                            rig_for_ind
                                .persist_decomposed_project(
                                    &rig_doc,
                                    &master_png,
                                    &psd_bytes,
                                    &report_dto,
                                )
                                .map_err(|e| format!("持久化工业拆层绑定工程失败：{e}"))?;

                            Ok(DecomposeImageResponse {
                                project: build_project_detail(&rig_doc),
                                decompose_report: report_dto,
                            })
                        },
                    )
                    .await
                    .map_err(|_| {
                        HttpApiError::new(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            id,
                            ApiErrorCode::InternalError,
                            "工业拆件工作线程异常",
                            false,
                        )
                    })?;

                    match ind_res {
                        Ok(response) => return Ok(response),
                        Err(reason) => {
                            fallback_reason = Some(reason);
                        }
                    }
                }
            }
        }

        // 优雅降级为 hybrid_cloud，并附带清晰诊断 warning
        let reason_txt = fallback_reason
            .unwrap_or_else(|| "本地 See-through 工业拆件环境未就绪".to_owned());
        if is_v4 {
            warnings.push(format!(
                "工业 60-80 层 v4 引擎已优雅降级为端云精拆（hybrid_cloud）：{reason_txt}"
            ));
        } else {
            warnings.push(format!(
                "工业 31 层 v3 引擎已优雅降级为端云精拆（hybrid_cloud）：{reason_txt}"
            ));
        }
        req_mode = RequestedDecomposeMode::HybridCloud;
    }

    let mode = match req_mode {
        RequestedDecomposeMode::LocalFast | RequestedDecomposeMode::TurnaroundV5 => {
            DecomposeMode::LocalFast
        }
        RequestedDecomposeMode::HybridCloud
        | RequestedDecomposeMode::IndustrialV3
        | RequestedDecomposeMode::IndustrialV4 => DecomposeMode::HybridCloud,
    };

    // 4. Stage 1：仅在重 CPU 标准化预处理期间持有 heavy_slots，返回后立即释放，避免跨 Stage 2 75s 网络 I/O 占锁
    let permit_stage1 = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    let (std_png, _std_w, _std_h, orig_had_transparent_bg, landmarks) =
        tokio::task::spawn_blocking(move || {
            let _permit = permit_stage1;
            prepare_standardized_source(&image_bytes, target_max_dim)
        })
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "标准化原图预处理工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(RigServiceError::from(err), id))?;

    // 5. Stage 2：若为 hybrid_cloud，按插件 cloud_slots 并发调度云端盲区补全（单路 75s 超时与无渠道优雅降级）
    let mut cloud_set = CloudInpaintSet::default();
    let mut cloud_profile_used: Option<String> = None;
    let mut cloud_model_used: Option<String> = None;

    if mode == DecomposeMode::HybridCloud {
        match core.profiles() {
            Err(err) => {
                let safe_msg = sanitize_cloud_warning_text(&err.to_string());
                warnings.push(format!(
                    "读取云端渠道列表失败（{safe_msg}），已自动回退本地修复器"
                ));
            }
            Ok(profiles) => {
                let (target_opt, select_warn) = select_cloud_edit_target(
                    &profiles,
                    req.profile_id.as_deref(),
                    req.model.as_deref(),
                );
                if let Some(w) = select_warn {
                    warnings.push(w);
                }
                if let Some(target) = target_opt {
                    if std_png.len() > 16 * 1024 * 1024 {
                        warnings.push(
                            "标准化 PNG 体积超过单张参考图 16 MiB 限制，已跳过云端盲区补全并回退本地修复器"
                                .to_owned(),
                        );
                    } else {
                        cloud_profile_used = Some(target.profile_id.clone());
                        cloud_model_used = Some(target.model.clone());
                        let all_specs = build_cloud_inpaint_prompts(&landmarks);
                        let source_arc = Arc::new(std_png.clone());

                        // 若当前快照来自工业 v3 插件（含 5 槽），降级到 hybrid_cloud 时映射回标准 4 槽提示词
                        let has_hybrid_slot = plugin_snap.cloud_slots.iter().any(|s| {
                            matches!(
                                s.as_str(),
                                "face_clean"
                                    | "eyes_sclera_clean"
                                    | "mouth_open_ref"
                                    | "hair_back_clean"
                            )
                        });
                        let active_slots: Vec<String> = if has_hybrid_slot {
                            plugin_snap.cloud_slots.clone()
                        } else {
                            vec![
                                "face_clean".to_owned(),
                                "eyes_sclera_clean".to_owned(),
                                "mouth_open_ref".to_owned(),
                                "hair_back_clean".to_owned(),
                            ]
                        };

                        let mut tasks = Vec::new();
                        for slot_name in &active_slots {
                            if let Some(spec) = all_specs.iter().find(|s| &s.slot == slot_name) {
                                let prompt = plugin_snap
                                    .plate_prompt_overrides
                                    .get(&spec.slot)
                                    .cloned()
                                    .unwrap_or_else(|| spec.prompt.clone());
                                tasks.push(run_single_cloud_inpaint_slot(
                                    core.clone(),
                                    target.clone(),
                                    spec.slot.clone(),
                                    prompt,
                                    source_arc.clone(),
                                    CLOUD_INPAINT_SLOT_TIMEOUT_SECS,
                                ));
                            }
                        }

                        let results = join_all(tasks).await;
                        for (slot, bytes_opt, warn_opt) in results {
                            if let Some(w) = warn_opt {
                                warnings.push(w);
                            }
                            if let Some(bytes) = bytes_opt {
                                match slot.as_str() {
                                    "face_clean" => cloud_set.face_clean = Some(bytes),
                                    "eyes_sclera_clean" => {
                                        cloud_set.eyes_sclera_clean = Some(bytes)
                                    }
                                    "mouth_open_ref" => cloud_set.mouth_open_ref = Some(bytes),
                                    "hair_back_clean" => cloud_set.hair_back_clean = Some(bytes),
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 6. Stage 3：多尺度配准 + 色彩校准 + 16-21 层 Cubism PSD 拆层 + 自动绑定 + 原子落盘
    // 重新获取 heavy_slots 许可并移入 spawn_blocking 直至完成
    let permit_stage3 = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    let host_snapshot = plugin_snap.host;
    let preset_id = plugin_snap.preset_id;
    let min_align_ncc = plugin_snap.min_align_ncc;
    let rig_for_blocking = rig.clone();

    tokio::task::spawn_blocking(move || -> Result<DecomposeImageResponse, RigServiceError> {
        let _permit = permit_stage3;
        let decompose_opts = DecomposeOptions {
            project_name,
            mode,
            target_max_dim,
            manual_landmarks: Some(landmarks),
            preset_id,
            source_already_standardized: true,
            min_align_ncc,
        };
        let output = decompose_image_with_inpaint(
            &std_png,
            &cloud_set,
            &decompose_opts,
            Some(&host_snapshot),
        )?;

        let cloud_hits = output
            .report
            .aux_reports
            .iter()
            .filter(|r| r.source == "cloud_aligned")
            .count();
        let cloud_fallbacks = output.report.aux_reports.len().saturating_sub(cloud_hits);
        let mut merged_warnings = warnings;
        merged_warnings.extend(output.report.warnings);

        let report_dto = DecomposeReportDto {
            mode: decompose_mode_slug(mode).to_owned(),
            width: output.report.width,
            height: output.report.height,
            had_transparent_bg: orig_had_transparent_bg,
            layer_count: output.report.layer_count,
            cloud_profile_used,
            cloud_model_used,
            cloud_hits,
            cloud_fallbacks,
            aux_reports: output
                .report
                .aux_reports
                .into_iter()
                .map(AuxiliaryAlignReportDto::from)
                .collect(),
            warnings: merged_warnings,
        };

        rig_for_blocking.persist_decomposed_project(
            &output.rig_doc,
            &std_png,
            &output.psd_bytes,
            &report_dto,
        )?;

        Ok(DecomposeImageResponse {
            project: build_project_detail(&output.rig_doc),
            decompose_report: report_dto,
        })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "单图自动拆层与绑定工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))
}

pub(crate) async fn auto_rig_inner(
    rig: Arc<RigService>,
    project_id: String,
    req: AutoRigRequest,
    id: Uuid,
) -> Result<RigProjectDetail, HttpApiError> {
    let permit = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rig.auto_rig(&project_id, req)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "自动绑定工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))
}

async fn export_gif_with_permit(
    rig: Arc<RigService>,
    core: Arc<StudioCore>,
    project_id: String,
    req: ExportGifRequest,
    permit: OwnedSemaphorePermit,
    id: Uuid,
) -> Result<(ExportGifResponse, Vec<u8>), HttpApiError> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rig.export_gif_to_disk(&project_id, &req, &core)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "导出预览 GIF 工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))
}

pub(crate) async fn export_gif_inner(
    rig: Arc<RigService>,
    core: Arc<StudioCore>,
    project_id: String,
    req: ExportGifRequest,
    id: Uuid,
) -> Result<(ExportGifResponse, Vec<u8>), HttpApiError> {
    let permit = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    export_gif_with_permit(rig, core, project_id, req, permit, id).await
}

pub(crate) async fn render_motion_gif_inner(
    rig: Arc<RigService>,
    core: Arc<StudioCore>,
    project_id: String,
    req: RenderMotionGifRequest,
    id: Uuid,
) -> Result<(RenderMotionGifResponse, Vec<u8>), HttpApiError> {
    let permit = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rig.render_motion_gif_to_disk(&project_id, &req, &core)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "渲染 3D 动作 GIF 工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))
}

pub(crate) async fn push_to_video_inner(
    rig: Arc<RigService>,
    core: Arc<StudioCore>,
    video: Option<Arc<VideoService>>,
    project_id: String,
    req: PushToVideoRequest,
    id: Uuid,
) -> Result<PushToVideoResponse, HttpApiError> {
    let safe_pid = validate_project_id(&project_id).map_err(|msg| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        )
    })?;
    let target_vid = match req
        .video_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(v) => Some(validate_identifier(v, "videoProjectId").map_err(|msg| {
            HttpApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                id,
                ApiErrorCode::InvalidRequest,
                msg,
                false,
            )
        })?),
        None => None,
    };

    let (preset, _) =
        parse_motion_preset(req.motion.as_deref()).map_err(|err| map_rig_error(err, id))?;
    let permit = rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;

    let gif_req = ExportGifRequest {
        motion: req.motion.clone(),
        width: req.width,
        height: req.height,
        fps: req.fps,
        frames: req.frames,
        save_to_gallery: Some(true),
    };
    let rig_for_blocking = rig.clone();
    let safe_pid_for_blocking = safe_pid.clone();
    let (gif_resp, doc_name, frame_path) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (gif_resp, _) =
            rig_for_blocking.export_gif_to_disk(&safe_pid_for_blocking, &gif_req, &core)?;
        let (doc_name, frame_path) = rig_for_blocking.render_motion_keyframe_png(
            &safe_pid_for_blocking,
            preset,
            gif_resp.width,
            gif_resp.height,
        )?;
        Ok::<_, RigServiceError>((gif_resp, doc_name, frame_path))
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "导出视频动画资产工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))?;

    let frame_saved_path = frame_path.to_string_lossy().into_owned();
    let Some(video_svc) = video else {
        return Ok(PushToVideoResponse {
            attached: false,
            file_name: gif_resp.file_name,
            saved_path: gif_resp.saved_path,
            byte_len: gif_resp.byte_len,
            frame_saved_path,
            width: gif_resp.width,
            height: gif_resp.height,
            frames: gif_resp.frames,
            fps: gif_resp.fps,
            motion: gif_resp.motion,
            job_id: gif_resp.job_id,
            asset_id: gif_resp.asset_id,
            gallery_note: gif_resp.gallery_note,
            video_project_id: None,
            created_video_project: None,
            media_id: None,
            video_project: None,
            note: Some(
                "视频服务未启用，已导出预览动画 GIF 并收录作品图库，稍后可从图库导入视频工程"
                    .to_owned(),
            ),
        });
    };

    let clip_duration_ms =
        (((gif_resp.frames as u64) * 1000) / (gif_resp.fps.max(1) as u64)).clamp(1500, 15_000);
    let clip_label = format!("SoulRig-{doc_name}");
    let video_result = tokio::task::spawn_blocking(move || {
        let (vid, created_video_project) = match target_vid {
            Some(existing_id) => {
                let _ = video_svc.get_project(&existing_id)?;
                (existing_id, false)
            }
            None => {
                let proj = video_svc.create_project(&format!("SoulRig · {doc_name}"))?;
                (proj.id, true)
            }
        };
        let media = video_svc.register_image_asset(&frame_path, &clip_label)?;
        let updated_proj = video_svc.attach_image_clip(
            &vid,
            &media.media_id,
            clip_duration_ms,
            KenBurnsMotion::ZoomIn,
        )?;
        Ok::<_, VideoServiceError>((vid, created_video_project, media.media_id, updated_proj))
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "导入视频工程工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_video_error(err, id))?;

    let (video_project_id, created_video_project, media_id, video_project) = video_result;
    Ok(PushToVideoResponse {
        attached: true,
        file_name: gif_resp.file_name,
        saved_path: gif_resp.saved_path,
        byte_len: gif_resp.byte_len,
        frame_saved_path,
        width: gif_resp.width,
        height: gif_resp.height,
        frames: gif_resp.frames,
        fps: gif_resp.fps,
        motion: gif_resp.motion,
        job_id: gif_resp.job_id,
        asset_id: gif_resp.asset_id,
        gallery_note: gif_resp.gallery_note,
        video_project_id: Some(video_project_id),
        created_video_project: Some(created_video_project),
        media_id: Some(media_id),
        video_project: Some(video_project),
        note: Some("已导出预览 GIF 入图库，并将高清关键帧挂入视频工程 V1 主轨".to_owned()),
    })
}

// ============================================================================
// Creative Studio v4.3 三大工位新增接口：
//   工位 ① MicroMotion (.microrig 保原画 12-18 层微动构建 + #080B12 验边 & PSNR>=38dB 门禁)
//   工位 ② AlphaVideoStage (.avloop 首尾帧锁死 I2V + 双通道 Packed H.264/MP4 + AgentSoul 舞台推送)
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigBuildRequest {
    pub name: Option<String>,
    pub image_base64: Option<String>,
    pub image_path: Option<String>,
    pub preset_id: Option<String>,
    #[serde(default = "default_bool_true")]
    pub decontaminate_edges: bool,
    pub output_dir: Option<String>,
}

fn default_bool_true() -> bool {
    true
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigBuildResponse {
    pub project: RigProjectDetail,
    pub receipt: studio_core::microrig::MicroRigExportReceipt,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportMicroRigRequest {
    pub output_dir: Option<String>,
    #[serde(default = "default_bool_true")]
    pub decontaminate_edges: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopPackRequest {
    pub name: Option<String>,
    /// 模式 A：对外部视频文件（去背或纯色底抠像）打包双通道 .avloop
    pub source_video_path: Option<String>,
    pub key_color_hex: Option<String>,
    /// 模式 B：对透明 PNG 序列目录打包双通道 .avloop
    pub png_sequence_dir: Option<String>,
    /// 模式 C：对单张立绘（Base64、本机路径或现有 rigId）合成无缝周期呼吸循环并打包 .avloop
    pub portrait_base64: Option<String>,
    pub portrait_path: Option<String>,
    pub rig_id: Option<String>,
    pub fps: Option<u32>,
    pub duration_seconds: Option<u32>,
    pub output_dir: Option<String>,
    #[serde(default)]
    pub push_to_stage: bool,
    pub target_stage_dir: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopPackResponse {
    pub pack: studio_core::avloop::AvLoopPackReceipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_push: Option<studio_core::avloop::AvLoopStagePushReceipt>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopPushStageRequest {
    pub bundle_dir: String,
    pub target_stage_dir: Option<String>,
}

fn built_microrig_to_psd_doc(built: &studio_core::microrig::BuiltMicroRig) -> PsdDocument {
    let w = built.manifest.canvas_width;
    let h = built.manifest.canvas_height;
    let mut layers = Vec::with_capacity(built.layers.len());
    for (idx, item) in built.layers.iter().enumerate() {
        let cb = item.spec.crop_box;
        let cw = cb.width.max(1);
        let ch = cb.height.max(1);
        let mut cropped_rgba = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
        for y in cb.y..(cb.y + ch).min(h) {
            for x in cb.x..(cb.x + cw).min(w) {
                cropped_rgba.extend_from_slice(&item.image.get_pixel(x, y).0);
            }
        }
        layers.push(PsdLayer {
            name: item.spec.id.clone(),
            folder_path: vec![item.spec.group.clone()],
            left: cb.x as i32,
            top: cb.y as i32,
            width: cw,
            height: ch,
            opacity: 255,
            visible: true,
            clipping: false,
            blend_mode: studio_rig::ir::BlendMode::Normal,
            raw_blend_key: *b"norm",
            layer_id: Some((idx + 1) as u32),
            rgba: cropped_rgba,
        });
    }
    PsdDocument {
        width: w,
        height: h,
        layers,
    }
}

fn load_image_bytes_from_base64_or_path(
    b64_opt: Option<&str>,
    path_opt: Option<&str>,
    id: Uuid,
) -> Result<Vec<u8>, HttpApiError> {
    if let Some(b64) = b64_opt.map(str::trim).filter(|s| !s.is_empty()) {
        return base64_decode_bounded(b64, MAX_DECOMPOSE_IMAGE_BYTES).map_err(|err| match err {
            Base64DecodeError::TooLarge => HttpApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                id,
                ApiErrorCode::InvalidRequest,
                "上传立绘大小超过 24 MiB 安全上限",
                false,
            ),
            Base64DecodeError::Invalid => HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "imageBase64 解码失败：非法的 Base64 编码",
                false,
            ),
        });
    }
    if let Some(raw_p) = path_opt.map(str::trim).filter(|s| !s.is_empty()) {
        if path_contains_parent_dir(raw_p) {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "图像路径不允许包含 '..'",
                false,
            ));
        }
        let bytes = fs::read(raw_p).map_err(|e| {
            HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                format!("读取本机立绘文件 '{raw_p}' 失败：{e}"),
                false,
            )
        })?;
        if bytes.is_empty() || bytes.len() > MAX_DECOMPOSE_IMAGE_BYTES {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "立绘文件为空或超过 24 MiB 安全上限",
                false,
            ));
        }
        return Ok(bytes);
    }
    Err(HttpApiError::new(
        StatusCode::BAD_REQUEST,
        id,
        ApiErrorCode::InvalidRequest,
        "必须提供 imageBase64 或 imagePath",
        false,
    ))
}

async fn microrig_build_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(req): Json<MicroRigBuildRequest>,
) -> Result<Json<SuccessEnvelope<MicroRigBuildResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let project_name = sanitize_project_name(req.name.as_deref(), "精品微动立绘")
        .map_err(|err| map_rig_error(err, id))?;
    let image_bytes = load_image_bytes_from_base64_or_path(
        req.image_base64.as_deref(),
        req.image_path.as_deref(),
        id,
    )?;

    let permit = state
        .inner
        .rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    let rig = state.inner.rig.clone();
    let preset_id = req.preset_id.clone();
    let decontaminate = req.decontaminate_edges;
    let explicit_out = req.output_dir.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<MicroRigBuildResponse, RigServiceError> {
        let _permit = permit;
        let opts = studio_core::microrig::MicroRigBuildOptions {
            decontaminate_edges: decontaminate,
            feather_px: 6.0,
        };
        let built = studio_core::microrig::build_microrig_from_bytes(&project_name, &image_bytes, opts)
            .map_err(|e| RigServiceError::InvalidRequest(e.to_string()))?;

        let psd_doc = built_microrig_to_psd_doc(&built);
        let psd_bytes = write_psd(&psd_doc)
            .map_err(|e| RigServiceError::Internal(format!("打包微动 PSD 缓存失败：{e}")))?;

        let host_snap = rig
            .plugins
            .read()
            .map_err(|_| RigServiceError::Internal("插件宿主锁损坏".into()))?
            .clone();
        let verified_preset = RigService::verify_requested_preset(&host_snap, preset_id.as_deref())?;
        let auto_opts = AutoRigOptions {
            project_name: project_name.clone(),
            preset_id: verified_preset,
            ..Default::default()
        };
        let mut rig_doc = auto_rig_from_layers(
            &psd_doc.layers,
            psd_doc.width,
            psd_doc.height,
            &auto_opts,
            Some(&host_snap),
        )?;
        rig_doc.metadata.insert(
            "workstation".to_owned(),
            serde_json::Value::String("micromotion".to_owned()),
        );
        if let Ok(qc_val) = serde_json::to_value(&built.manifest.qc) {
            rig_doc.metadata.insert("microrig_qc".to_owned(), qc_val);
        }

        rig.persist_project(&rig_doc, Some(&psd_bytes))?;
        let pdir = rig.project_dir(&rig_doc.id)?;
        let _ = atomic_write_file(&pdir.join("source.png"), &image_bytes);

        let target_export_parent = match explicit_out.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                if path_contains_parent_dir(custom) {
                    return Err(RigServiceError::InvalidRequest(
                        "outputDir 不允许包含 '..'".into(),
                    ));
                }
                PathBuf::from(custom)
            }
            None => pdir.join("exports"),
        };
        fs::create_dir_all(&target_export_parent)?;
        let receipt = studio_core::microrig::export_microrig_bundle(&built, &target_export_parent, &project_name)
            .map_err(|e| RigServiceError::Internal(e.to_string()))?;

        Ok(MicroRigBuildResponse {
            project: build_project_detail(&rig_doc),
            receipt,
        })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "构建精品微动立绘工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))?;

    record_activity(
        &state,
        "rig_microrig_build",
        format!(
            "精品微动构建「{}」（{} 层 · PSNR {:.2} dB · 亮边比 {:.2}%）",
            res.project.name,
            res.receipt.layer_count,
            res.receipt.qc.psnr_db,
            res.receipt.qc.bright_fringe_ratio * 100.0
        ),
        "microrig",
        Some(res.project.id.clone()),
        res.receipt.qc.passed_gate,
        started,
    );
    Ok(success(id, res))
}

async fn export_microrig_handler(
    State(state): State<RigRouterInnerState>,
    AxumPath(project_id): AxumPath<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<studio_core::microrig::MicroRigExportReceipt>>, HttpApiError> {
    let id = request_id(&headers);
    let req: ExportMicroRigRequest = parse_optional_json(&body, id)?;
    let permit = state
        .inner
        .rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    let rig = state.inner.rig.clone();

    let receipt = tokio::task::spawn_blocking(move || -> Result<studio_core::microrig::MicroRigExportReceipt, RigServiceError> {
        let _permit = permit;
        let doc = rig.load_document(&project_id)?;
        let pdir = rig.project_dir(&doc.id)?;
        let src_png = pdir.join("source.png");
        let image_bytes = if src_png.is_file() {
            fs::read(&src_png)?
        } else {
            let params = current_param_values(&doc);
            let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
            render_frame_png(
                &doc,
                &evaluated,
                doc.canvas.width.clamp(64, 2048),
                doc.canvas.height.clamp(64, 2048),
                None,
            )?
        };
        let built = studio_core::microrig::build_microrig_from_bytes(
            &doc.name,
            &image_bytes,
            studio_core::microrig::MicroRigBuildOptions {
                decontaminate_edges: req.decontaminate_edges,
                feather_px: 6.0,
            },
        )
        .map_err(|e| RigServiceError::Internal(e.to_string()))?;

        let export_parent = match req.output_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                if path_contains_parent_dir(custom) {
                    return Err(RigServiceError::InvalidRequest("outputDir 不允许包含 '..'".into()));
                }
                PathBuf::from(custom)
            }
            None => pdir.join("exports"),
        };
        fs::create_dir_all(&export_parent)?;
        studio_core::microrig::export_microrig_bundle(&built, &export_parent, &doc.name)
            .map_err(|e| RigServiceError::Internal(e.to_string()))
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "导出 .microrig 工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))?;

    Ok(success(id, receipt))
}

async fn avloop_submit_i2v_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(params): Json<studio_core::avloop::LockedLoopI2vParams>,
) -> Result<(StatusCode, Json<SuccessEnvelope<studio_api::JobReceipt>>), HttpApiError> {
    let id = request_id(&headers);
    let video_req = studio_core::avloop::build_locked_loop_video_request(params).map_err(|err| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            err.code,
            err.message,
            err.retryable,
        )
    })?;

    let (receipt, created) = state
        .inner
        .core
        .enqueue_video_generate_job(id, &video_req)
        .map_err(|err| HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            err.to_string(),
            false,
        ))?;

    if created {
        let core = state.inner.core.clone();
        let video_opt = state.inner.video.clone();
        let job_id = receipt.job_id;
        tokio::spawn(async move {
            if let Err(err) = core.run_video_generate_job(job_id, video_opt.as_deref()).await {
                tracing::error!(job_id = %job_id, error = %err, "avloop locked first=last I2V job failed");
                let _ = core.fail_image_job(job_id, &err);
            }
        });
    }

    record_activity(
        &state,
        "rig_avloop_submit_i2v",
        format!("提交首尾帧锁死透明循环视频 I2V 任务 {}", receipt.job_id),
        "video_job",
        Some(receipt.job_id.to_string()),
        true,
        Instant::now(),
    );

    Ok((StatusCode::ACCEPTED, success(id, receipt)))
}

async fn avloop_pack_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(req): Json<AvLoopPackRequest>,
) -> Result<Json<SuccessEnvelope<AvLoopPackResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let slug = sanitize_project_name(req.name.as_deref(), "stage_avatar")
        .map_err(|err| map_rig_error(err, id))?;
    let ffmpeg_bin = state
        .inner
        .video
        .as_ref()
        .map(|v| v.ffmpeg_bin_path())
        .unwrap_or_else(|| {
            PathBuf::from(
                std::env::var("STUDIO_FFMPEG_BIN").unwrap_or_else(|_| "ffmpeg".to_owned()),
            )
        });
    let studio_data_dir = state.inner.core.data_dir().to_path_buf();
    let rig = state.inner.rig.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<AvLoopPackResponse, String> {
        let out_parent = match req.output_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                if path_contains_parent_dir(custom) {
                    return Err("outputDir 不允许包含 '..'".to_owned());
                }
                PathBuf::from(custom)
            }
            None => studio_data_dir.join("avloop-packages"),
        };
        fs::create_dir_all(&out_parent).map_err(|e| format!("创建 avloop 输出目录失败：{e}"))?;

        let fps = req.fps.unwrap_or(24).clamp(12, 60);
        let duration_secs = req.duration_seconds.unwrap_or(4).clamp(2, 10);

        let pack = if let Some(vp) = req
            .source_video_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if path_contains_parent_dir(vp) {
                return Err("sourceVideoPath 不允许包含 '..'".to_owned());
            }
            studio_core::avloop::pack_video_file_to_avloop(
                &ffmpeg_bin,
                Path::new(vp),
                req.key_color_hex.as_deref(),
                Some(fps),
                &out_parent,
                &slug,
            )
            .map_err(|e| e.to_string())?
        } else if let Some(seq_dir) = req
            .png_sequence_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if path_contains_parent_dir(seq_dir) {
                return Err("pngSequenceDir 不允许包含 '..'".to_owned());
            }
            studio_core::avloop::pack_png_sequence_dir_to_avloop(
                &ffmpeg_bin,
                Path::new(seq_dir),
                fps,
                &out_parent,
                &slug,
            )
            .map_err(|e| e.to_string())?
        } else if req.portrait_base64.is_some() || req.portrait_path.is_some() {
            let portrait_bytes = load_image_bytes_from_base64_or_path(
                req.portrait_base64.as_deref(),
                req.portrait_path.as_deref(),
                id,
            )
            .map_err(|e| e.error.message)?;
            studio_core::avloop::pack_portrait_breathing_loop_to_avloop(
                &ffmpeg_bin,
                &portrait_bytes,
                duration_secs,
                fps,
                &out_parent,
                &slug,
            )
            .map_err(|e| e.to_string())?
        } else if let Some(rig_id) = req
            .rig_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let doc = rig.load_document(rig_id).map_err(|e| e.to_string())?;
            let params = current_param_values(&doc);
            let evaluated = RigRuntime::evaluate_with_params(&doc, &params, Vec::new());
            let frame_png = render_frame_png(
                &doc,
                &evaluated,
                doc.canvas.width.clamp(64, 2048),
                doc.canvas.height.clamp(64, 2048),
                None,
            )
            .map_err(|e| e.to_string())?;
            studio_core::avloop::pack_portrait_breathing_loop_to_avloop(
                &ffmpeg_bin,
                &frame_png,
                duration_secs,
                fps,
                &out_parent,
                &slug,
            )
            .map_err(|e| e.to_string())?
        } else {
            return Err(
                "请提供 sourceVideoPath、pngSequenceDir、portraitPath/portraitBase64 或 rigId 之一"
                    .to_owned(),
            );
        };

        let stage_push = if req.push_to_stage {
            let explicit_stage = req
                .target_stage_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            if let Some(ref st) = explicit_stage {
                if path_contains_parent_dir(&st.to_string_lossy()) {
                    return Err("targetStageDir 不允许包含 '..'".to_owned());
                }
            }
            Some(
                studio_core::avloop::push_avloop_to_agentsoul_stage(
                    Path::new(&pack.bundle_dir),
                    explicit_stage.as_deref(),
                    &studio_data_dir,
                )
                .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        Ok(AvLoopPackResponse { pack, stage_push })
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "打包双通道 .avloop 工作线程异常",
            false,
        )
    })?
    .map_err(|msg| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        )
    })?;

    record_activity(
        &state,
        "rig_avloop_pack",
        format!(
            "双通道 .avloop 打包完成（{}x{} · 8px Guard Band -> {}px）",
            res.pack.manifest.logical_width,
            res.pack.manifest.logical_height,
            res.pack.manifest.packed_width
        ),
        "avloop",
        Some(res.pack.bundle_dir.clone()),
        true,
        started,
    );

    Ok(success(id, res))
}

async fn avloop_push_stage_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(req): Json<AvLoopPushStageRequest>,
) -> Result<Json<SuccessEnvelope<studio_core::avloop::AvLoopStagePushReceipt>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    if path_contains_parent_dir(&req.bundle_dir) {
        return Err(HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            "bundleDir 不允许包含 '..'",
            false,
        ));
    }
    if let Some(ref t) = req.target_stage_dir {
        if path_contains_parent_dir(t) {
            return Err(HttpApiError::new(
                StatusCode::BAD_REQUEST,
                id,
                ApiErrorCode::InvalidRequest,
                "targetStageDir 不允许包含 '..'",
                false,
            ));
        }
    }
    let bundle_dir = PathBuf::from(req.bundle_dir.trim());
    let explicit_stage = req
        .target_stage_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let studio_data = state.inner.core.data_dir().to_path_buf();

    let receipt = tokio::task::spawn_blocking(move || {
        studio_core::avloop::push_avloop_to_agentsoul_stage(
            &bundle_dir,
            explicit_stage.as_deref(),
            &studio_data,
        )
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "推送 AgentSoul 舞台工作线程异常",
            false,
        )
    })?
    .map_err(|e| {
        HttpApiError::new(
            StatusCode::BAD_REQUEST,
            id,
            ApiErrorCode::InvalidRequest,
            e.to_string(),
            false,
        )
    })?;

    record_activity(
        &state,
        "rig_avloop_push_stage",
        format!("推送 .avloop 至 AgentSoul 舞台目录 {}", receipt.target_bundle_dir),
        "avloop_stage",
        Some(receipt.target_bundle_dir.clone()),
        true,
        started,
    );

    Ok(success(id, receipt))
}

// ============================================================================
// HTTP 路由装配（Bearer /api/v1/... 与 Agent /api/v1/agent/...）
// ============================================================================

fn build_rig_routes(prefix: &str, state: RigRouterInnerState) -> Router {
    let p = |suffix: &str| format!("{prefix}{suffix}");

    // 仅对 import-psd / decompose-image / microrig/build / avloop/pack 放宽至 48 MiB body limit，绝不全局放开
    let import_router = Router::new()
        .route(&p("/rigs/import-psd"), post(import_psd_handler))
        .route(&p("/rigs/decompose-image"), post(decompose_image_handler))
        .route(&p("/rigs/decompose-turnaround"), post(decompose_turnaround_handler))
        .route(&p("/rigs/microrig/build"), post(microrig_build_handler))
        .route(&p("/rigs/avloop/pack"), post(avloop_pack_handler))
        .layer(DefaultBodyLimit::max(MAX_RIG_LARGE_UPLOAD_HTTP_BODY_BYTES));

    let standard_router = Router::new()
        .route(&p("/rigs"), get(list_rigs))
        .route(&p("/rigs/motions"), get(list_motions_handler))
        .route(&p("/rigs/demo"), post(create_demo_handler))
        .route(&p("/rigs/{id}"), get(get_rig).delete(delete_rig))
        .route(&p("/rigs/{id}/auto-rig"), post(auto_rig_handler))
        .route(&p("/rigs/{id}/layers/{layer_id}"), put(update_layer_handler))
        .route(&p("/rigs/{id}/parameters"), put(update_parameters_handler))
        .route(&p("/rigs/{id}/physics"), put(update_physics_handler))
        .route(
            &p("/rigs/{id}/export/soulrig"),
            get(export_soulrig_download).post(export_soulrig_save),
        )
        .route(
            &p("/rigs/{id}/export/psd"),
            get(export_psd_download).post(export_psd_save),
        )
        .route(
            &p("/rigs/{id}/export/microrig"),
            post(export_microrig_handler),
        )
        .route(&p("/rigs/{id}/export/gif"), post(export_gif_handler))
        .route(
            &p("/rigs/{id}/render-motion-gif"),
            post(render_motion_gif_handler),
        )
        .route(&p("/rigs/{id}/render-frame"), post(render_frame_handler))
        .route(&p("/rigs/{id}/push-to-video"), post(push_to_video_handler))
        .route(&p("/rigs/avloop/submit-i2v"), post(avloop_submit_i2v_handler))
        .route(&p("/rigs/avloop/push-stage"), post(avloop_push_stage_handler))
        .route(&p("/rig-plugins"), get(list_plugins_handler))
        .route(&p("/rig-plugins/reload"), post(reload_plugins_handler))
        .route(
            &p("/rig-plugins/{plugin_id}/toggle"),
            post(toggle_plugin_handler),
        )
        .route(&p("/rigs/plugins"), get(list_plugins_handler))
        .route(&p("/rigs/plugins/reload"), post(reload_plugins_handler))
        .route(
            &p("/rigs/plugins/{plugin_id}/toggle"),
            post(toggle_plugin_handler),
        )
        .route(
            &p("/rigs/{id}/export/plugin/{plugin_id}"),
            post(run_exporter_plugin_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_RIG_DEFAULT_HTTP_BODY_BYTES));

    Router::new()
        .merge(standard_router)
        .merge(import_router)
        .with_state(state)
}

/// Bearer 鉴权 SoulRig 路由组（`/api/v1/rigs...` & `/api/v1/rig-plugins...`）。
pub fn router_with_state(state: RigRouteState) -> Router {
    let wrapped = RigRouterInnerState {
        inner: state.clone(),
        source: "desktop",
    };
    build_rig_routes("/api/v1", wrapped)
        .route_layer(middleware::from_fn_with_state(state, authorize))
}

/// 本机 Agent 通道同构 SoulRig 路由组（`/api/v1/agent/rigs...` & `/api/v1/agent/rig-plugins...`，由 main.rs 挂载 `authorize_agent` 守卫）。
pub fn agent_router_with_state(state: RigRouteState) -> Router {
    let wrapped = RigRouterInnerState {
        inner: state,
        source: "agent-api",
    };
    build_rig_routes("/api/v1/agent", wrapped)
}

async fn authorize(
    State(state): State<RigRouteState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let id = request_id(request.headers());
    let authorized = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|token| state.core.authorize_bearer(token));
    if !authorized {
        return HttpApiError::new(
            StatusCode::UNAUTHORIZED,
            id,
            ApiErrorCode::Unauthorized,
            "Studio bearer token is missing or invalid",
            false,
        )
        .into_response();
    }
    next.run(request).await
}

fn record_activity(
    state: &RigRouterInnerState,
    action: &str,
    summary: String,
    target_kind: &str,
    target_id: Option<String>,
    ok: bool,
    started: Instant,
) {
    let elapsed_ms = (started.elapsed().as_millis() as u64).max(1);
    let _ = state.inner.activity.record(
        state.source,
        "studio_rig_project",
        action,
        summary,
        Some(target_kind.to_owned()),
        target_id,
        ok,
        elapsed_ms,
    );
}

// ============================================================================
// HTTP Handlers
// ============================================================================

async fn list_rigs(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<RigProjectListResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let rig = state.inner.rig.clone();
    let projects = tokio::task::spawn_blocking(move || rig.list_projects())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "列举 SoulRig 工程工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id))?;
    Ok(success(id, RigProjectListResponse { projects }))
}

async fn list_motions_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<RigMotionListResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let resp = state.inner.rig.list_motions();
    Ok(success(id, resp))
}

async fn create_demo_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<(StatusCode, Json<SuccessEnvelope<RigProjectDetailResponse>>), HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: CreateDemoRequest = parse_optional_json(&body, id)?;
    let res = create_demo_inner(state.inner.rig.clone(), req, id).await;
    match &res {
        Ok(project) => record_activity(
            &state,
            "create_demo",
            format!("创建 SoulRig 演示绑定工程「{}」", project.name),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "create_demo",
            format!("创建 SoulRig 演示绑定工程失败：{}", err.error.message),
            "rig",
            None,
            false,
            started,
        ),
    }
    Ok((
        StatusCode::CREATED,
        success(id, RigProjectDetailResponse { project: res? }),
    ))
}

async fn import_psd_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(req): Json<ImportPsdRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<RigProjectDetailResponse>>), HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let res = import_psd_inner(state.inner.rig.clone(), req, id).await;
    match &res {
        Ok(project) => record_activity(
            &state,
            "import_psd",
            format!("导入 PSD 并完成自动绑定「{}」", project.name),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "import_psd",
            format!("导入 PSD 自动绑定失败：{}", err.error.message),
            "rig",
            None,
            false,
            started,
        ),
    }
    Ok((
        StatusCode::CREATED,
        success(id, RigProjectDetailResponse { project: res? }),
    ))
}

async fn decompose_image_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(req): Json<DecomposeImageRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<DecomposeImageResponse>>), HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let res = decompose_image_inner(
        state.inner.rig.clone(),
        state.inner.core.clone(),
        req,
        id,
    )
    .await;
    match &res {
        Ok(outcome) => record_activity(
            &state,
            "decompose_image",
            format!(
                "单图自动拆层并完成绑定「{}」（{} 层，模式 {}）",
                outcome.project.name,
                outcome.decompose_report.layer_count,
                outcome.decompose_report.mode
            ),
            "rig",
            Some(outcome.project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "decompose_image",
            format!("单图自动拆层失败：{}", err.error.message),
            "rig",
            None,
            false,
            started,
        ),
    }
    Ok((StatusCode::CREATED, success(id, res?)))
}

async fn decompose_turnaround_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    Json(mut req): Json<DecomposeImageRequest>,
) -> Result<(StatusCode, Json<SuccessEnvelope<DecomposeImageResponse>>), HttpApiError> {
    req.mode = Some("turnaround_v5".to_owned());
    let id = request_id(&headers);
    let started = Instant::now();
    let res = decompose_image_inner(
        state.inner.rig.clone(),
        state.inner.core.clone(),
        req,
        id,
    )
    .await;
    match &res {
        Ok(outcome) => record_activity(
            &state,
            "decompose_turnaround",
            format!(
                "三视图 V5 多视角自动拆层并完成绑定「{}」（{} 层）",
                outcome.project.name, outcome.decompose_report.layer_count
            ),
            "rig",
            Some(outcome.project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "decompose_turnaround",
            format!("三视图 V5 自动拆层失败：{}", err.error.message),
            "rig",
            None,
            false,
            started,
        ),
    }
    Ok((StatusCode::CREATED, success(id, res?)))
}

async fn get_rig(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<SuccessEnvelope<RigProjectDetailResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let project_id = validate_project_id(&project_id).map_err(|msg| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        )
    })?;
    let rig = state.inner.rig.clone();
    let project = tokio::task::spawn_blocking(move || rig.get_project(&project_id))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "读取 SoulRig 工程工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id))?;
    Ok(success(id, RigProjectDetailResponse { project }))
}

async fn delete_rig(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<SuccessEnvelope<RigDeleteResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let project_id = validate_project_id(&project_id).map_err(|msg| {
        HttpApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            id,
            ApiErrorCode::InvalidRequest,
            msg,
            false,
        )
    })?;
    let rig = state.inner.rig.clone();
    let pid_for_task = project_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.delete_project(&pid_for_task))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "删除 SoulRig 工程工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(_) => record_activity(
            &state,
            "delete",
            format!("删除 SoulRig 工程「{project_id}」"),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "delete",
            format!("删除 SoulRig 工程失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn auto_rig_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<RigProjectDetailResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: AutoRigRequest = parse_optional_json(&body, id)?;
    let res = auto_rig_inner(state.inner.rig.clone(), project_id.clone(), req, id).await;
    match &res {
        Ok(project) => record_activity(
            &state,
            "auto_rig",
            format!("重跑 SoulRig 自动绑定「{}」", project.name),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "auto_rig",
            format!("重跑 SoulRig 自动绑定失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, RigProjectDetailResponse { project: res? }))
}

async fn update_layer_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath((project_id, layer_id)): AxumPath<(String, String)>,
    Json(req): Json<UpdateLayerRequest>,
) -> Result<Json<SuccessEnvelope<RigProjectDetailResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let lid_task = layer_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.update_layer(&pid_task, &lid_task, req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "更新图层属性工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(project) => record_activity(
            &state,
            "update_layer",
            format!("更新 SoulRig 图层「{layer_id}」属性"),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "update_layer",
            format!("更新 SoulRig 图层失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, RigProjectDetailResponse { project: res? }))
}

async fn update_parameters_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<UpdateParametersRequest>,
) -> Result<Json<SuccessEnvelope<RigProjectDetailResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.update_parameters(&pid_task, req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "更新绑定参数工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(project) => record_activity(
            &state,
            "update_params",
            format!("更新 SoulRig 绑定参数「{}」", project.name),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "update_params",
            format!("更新 SoulRig 绑定参数失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, RigProjectDetailResponse { project: res? }))
}

async fn update_physics_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    Json(req): Json<UpdatePhysicsRequest>,
) -> Result<Json<SuccessEnvelope<RigProjectDetailResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.update_physics(&pid_task, req))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "更新物理参数工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(project) => record_activity(
            &state,
            "update_physics",
            format!("调整 SoulRig 物理参数「{}」", project.name),
            "rig",
            Some(project.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "update_physics",
            format!("调整 SoulRig 物理参数失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, RigProjectDetailResponse { project: res? }))
}

async fn export_soulrig_download(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let rig = state.inner.rig.clone();
    let (file_name, bytes) =
        tokio::task::spawn_blocking(move || rig.export_soulrig_bytes(&project_id))
            .await
            .map_err(|_| {
                HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    "导出 .soulrig 工作线程异常",
                    false,
                )
            })?
            .map_err(|err| map_rig_error(err, id))?;
    let safe_name = safe_disposition_filename(&file_name);
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(response)
}

async fn export_soulrig_save(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<SuccessEnvelope<ExportSoulrigResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.export_soulrig_to_disk(&pid_task))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "保存 .soulrig 导出文件工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(out) => record_activity(
            &state,
            "export_soulrig",
            format!("导出 SoulRig 容器文件「{}」", out.file_name),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "export_soulrig",
            format!("导出 SoulRig 容器失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn export_psd_download(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let rig = state.inner.rig.clone();
    let (file_name, bytes, _) =
        tokio::task::spawn_blocking(move || rig.export_psd_bytes(&project_id))
            .await
            .map_err(|_| {
                HttpApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    id,
                    ApiErrorCode::InternalError,
                    "导出 PSD 工作线程异常",
                    false,
                )
            })?
            .map_err(|err| map_rig_error(err, id))?;
    let safe_name = safe_disposition_filename(&file_name);
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/vnd.adobe.photoshop"),
    );
    if let Ok(val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        response.headers_mut().insert(header::CONTENT_DISPOSITION, val);
    }
    Ok(response)
}

async fn export_psd_save(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<SuccessEnvelope<ExportPsdResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let res = tokio::task::spawn_blocking(move || rig.export_psd_to_disk(&pid_task))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "导出 PSD 落盘工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(out) => record_activity(
            &state,
            "export_psd",
            format!("导出标准分层 PSD「{}」（{} 层）", out.file_name, out.layer_count),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "export_psd",
            format!("导出分层 PSD 失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn export_gif_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<ExportGifResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: ExportGifRequest = parse_optional_json(&body, id)?;
    let res = export_gif_inner(
        state.inner.rig.clone(),
        state.inner.core.clone(),
        project_id.clone(),
        req,
        id,
    )
    .await;
    match &res {
        Ok((out, _)) => record_activity(
            &state,
            "export_gif",
            format!(
                "渲染导出 SoulRig 物理动画 GIF「{}」（{}x{}，{} 帧）",
                out.file_name, out.width, out.height, out.frames
            ),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "export_gif",
            format!("导出 SoulRig 预览 GIF 失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    let (outcome, _) = res?;
    Ok(success(id, outcome))
}

async fn render_motion_gif_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<RenderMotionGifResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: RenderMotionGifRequest = parse_optional_json(&body, id)?;
    let res = render_motion_gif_inner(
        state.inner.rig.clone(),
        state.inner.core.clone(),
        project_id.clone(),
        req,
        id,
    )
    .await;
    match &res {
        Ok((out, _)) => record_activity(
            &state,
            "render_motion_gif",
            format!(
                "渲染 SoulRig 3D 动作 GIF「{}」（{}，{}x{}）",
                out.file_name,
                out.motion_ids.join("+"),
                out.width,
                out.height
            ),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "render_motion_gif",
            format!("渲染 SoulRig 3D 动作 GIF 失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    let (outcome, _) = res?;
    Ok(success(id, outcome))
}

async fn render_frame_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Response, HttpApiError> {
    let id = request_id(&headers);
    let req: RenderFrameRequest = parse_optional_json(&body, id)?;
    let permit = state
        .inner
        .rig
        .try_acquire_heavy_slot()
        .map_err(|err| map_rig_error(err, id))?;
    let rig = state.inner.rig.clone();
    let png = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        rig.render_frame_png_bytes(&project_id, &req)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "渲染单帧 PNG 工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id))?;
    let mut response = Response::new(Body::from(png));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    Ok(response)
}

async fn push_to_video_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(project_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<PushToVideoResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: PushToVideoRequest = parse_optional_json(&body, id)?;
    let res = push_to_video_inner(
        state.inner.rig.clone(),
        state.inner.core.clone(),
        state.inner.video.clone(),
        project_id.clone(),
        req,
        id,
    )
    .await;
    match &res {
        Ok(out) => {
            let (kind, tid) = match &out.video_project_id {
                Some(vid) => ("video", Some(vid.clone())),
                None => ("rig", Some(project_id)),
            };
            record_activity(
                &state,
                "push_to_video",
                if out.attached {
                    "推送 SoulRig 动画资产至视频工程 V1 主轨".to_owned()
                } else {
                    "导出 SoulRig 动画 GIF 并收录作品图库".to_owned()
                },
                kind,
                tid,
                true,
                started,
            );
        }
        Err(err) => record_activity(
            &state,
            "push_to_video",
            format!("推送 SoulRig 至视频工程失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn list_plugins_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<RigPluginListResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let rig = state.inner.rig.clone();
    let resp = tokio::task::spawn_blocking(move || rig.list_plugins())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "查询插件列表工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id))?;
    Ok(success(id, resp))
}

async fn reload_plugins_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
) -> Result<Json<SuccessEnvelope<RigPluginReloadResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let res = tokio::task::spawn_blocking(move || rig.reload_plugins())
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "热重载插件工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(out) => record_activity(
            &state,
            "reload_plugins",
            format!(
                "零重启热重载 SoulRig 插件：共 {} 个（新增 {} / 更新 {} / 移除 {}）",
                out.report.total_loaded,
                out.report.added.len(),
                out.report.updated.len(),
                out.report.removed.len()
            ),
            "rig",
            None,
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "reload_plugins",
            format!("热重载 SoulRig 插件失败：{}", err.error.message),
            "rig",
            None,
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn toggle_plugin_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath(plugin_id): AxumPath<String>,
    Json(req): Json<TogglePluginRequest>,
) -> Result<Json<SuccessEnvelope<TogglePluginResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let rig = state.inner.rig.clone();
    let pid_task = plugin_id.clone();
    let enabled = req.enabled;
    let res = tokio::task::spawn_blocking(move || rig.toggle_plugin(&pid_task, enabled))
        .await
        .map_err(|_| {
            HttpApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                id,
                ApiErrorCode::InternalError,
                "切换插件启停工作线程异常",
                false,
            )
        })?
        .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(out) => record_activity(
            &state,
            "toggle_plugin",
            format!(
                "{} SoulRig 插件「{}」",
                if out.plugin.enabled { "启用" } else { "禁用" },
                out.plugin.id
            ),
            "rig",
            Some(out.plugin.id.clone()),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "toggle_plugin",
            format!("切换 SoulRig 插件启停失败：{}", err.error.message),
            "rig",
            Some(plugin_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

async fn run_exporter_plugin_handler(
    State(state): State<RigRouterInnerState>,
    headers: HeaderMap,
    AxumPath((project_id, plugin_id)): AxumPath<(String, String)>,
    body: axum::body::Bytes,
) -> Result<Json<SuccessEnvelope<RunExporterPluginResponse>>, HttpApiError> {
    let id = request_id(&headers);
    let started = Instant::now();
    let req: RunExporterPluginRequest = parse_optional_json(&body, id)?;
    let rig = state.inner.rig.clone();
    let pid_task = project_id.clone();
    let plg_task = plugin_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        rig.run_exporter_plugin(&pid_task, &plg_task, req)
    })
    .await
    .map_err(|_| {
        HttpApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            id,
            ApiErrorCode::InternalError,
            "执行导出插件工作线程异常",
            false,
        )
    })?
    .map_err(|err| map_rig_error(err, id));
    match &res {
        Ok(out) => record_activity(
            &state,
            "run_exporter_plugin",
            format!(
                "运行导出插件「{}」输出「{}」（{} B）",
                out.outcome.plugin_id, out.outcome.file_name, out.outcome.bytes_written
            ),
            "rig",
            Some(project_id),
            true,
            started,
        ),
        Err(err) => record_activity(
            &state,
            "run_exporter_plugin",
            format!("运行导出插件「{plugin_id}」失败：{}", err.error.message),
            "rig",
            Some(project_id),
            false,
            started,
        ),
    }
    Ok(success(id, res?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_ieee_standard_vector() {
        assert_eq!(compute_crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(compute_crc32(b""), 0x0000_0000);
    }

    #[test]
    fn validate_identifier_and_export_filename_block_traversal_and_windows_reserved_names() {
        assert_eq!(validate_identifier("rig_abc-01.v2", "id").unwrap(), "rig_abc-01.v2");
        for bad in [
            "",
            " ",
            ".",
            "..",
            "../etc",
            "a/b",
            "a\\b",
            "a..b",
            "has space",
            "bad\x01char",
            "CON",
            "con",
            "PRN",
            "aux",
            "NUL",
            "NUL.json",
            "COM1",
            "com9.soulrig",
            "LPT1",
            "lpt9.psd",
        ] {
            assert!(validate_identifier(bad, "id").is_err(), "should reject id {bad:?}");
        }
        assert!(validate_identifier(&"a".repeat(129), "id").is_err());

        assert_eq!(validate_export_filename("model.json").unwrap(), "model.json");
        assert_eq!(validate_export_filename("console.json").unwrap(), "console.json");
        for bad in [
            "",
            ".",
            "..",
            "../out.json",
            "sub/out.json",
            "a\\b.json",
            ".hidden",
            "a:b.json",
            "CON",
            "con.txt",
            "NUL.json",
            "AUX.psd",
            "PRN.soulrig",
            "COM1.json",
            "LPT9.out",
        ] {
            assert!(
                validate_export_filename(bad).is_err(),
                "should reject filename {bad:?}"
            );
        }
    }

    #[test]
    fn update_parameters_preserves_parameter_default_and_updates_current_value_only() {
        let dir = std::env::temp_dir().join(format!("studio-rig-param-default-{}", Uuid::new_v4()));
        let svc = RigService::open_at(&dir).unwrap();
        let demo = svc.create_demo(CreateDemoRequest::default()).unwrap();
        let orig_angle_x = demo
            .parameters
            .iter()
            .find(|p| p.id == "ParamAngleX")
            .unwrap()
            .clone();
        assert_eq!(orig_angle_x.default, 0.0);
        assert_eq!(orig_angle_x.value, 0.0);

        let mut vals = HashMap::new();
        vals.insert("ParamAngleX".to_owned(), 18.5);
        vals.insert("ParamEyeLOpen".to_owned(), 0.25);
        let updated = svc
            .update_parameters(&demo.id, UpdateParametersRequest { values: vals })
            .unwrap();

        let angle_x = updated
            .parameters
            .iter()
            .find(|p| p.id == "ParamAngleX")
            .unwrap();
        assert_eq!(angle_x.default, 0.0, "ParameterDef.default 不得被覆写");
        assert!((angle_x.value - 18.5).abs() < 1e-4);

        let eye_l = updated
            .parameters
            .iter()
            .find(|p| p.id == "ParamEyeLOpen")
            .unwrap();
        assert_eq!(eye_l.default, 1.0, "ParameterDef.default 必须保留出厂 1.0");
        assert!((eye_l.value - 0.25).abs() < 1e-4);

        // 重读持久化 .soulrig 二进制文件验证底层 ParameterDef.default 未被修改
        let persisted_doc = svc.load_document(&demo.id).unwrap();
        assert_eq!(persisted_doc.parameter_def("ParamAngleX").unwrap().default, 0.0);
        assert_eq!(persisted_doc.parameter_def("ParamEyeLOpen").unwrap().default, 1.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_rig_overrides_wire_into_auto_rig_options_and_generate_eye_white_masks_and_deformers() {
        let dir = std::env::temp_dir().join(format!("studio-rig-override-{}", Uuid::new_v4()));
        let svc = RigService::open_at(&dir).unwrap();

        // 构造 2 个无语义名称的测试图层，原始自动识别均为 Unknown，不会自动绑定眼白遮罩
        let make_square_layer = |name: &str, left: i32, top: i32, size: u32, id: u32| -> PsdLayer {
            let mut rgba = vec![0u8; (size * size * 4) as usize];
            for px in rgba.chunks_exact_mut(4) {
                px[0] = 220;
                px[1] = 230;
                px[2] = 250;
                px[3] = 255;
            }
            PsdLayer {
                name: name.to_owned(),
                folder_path: Vec::new(),
                left,
                top,
                width: size,
                height: size,
                opacity: 255,
                visible: true,
                clipping: false,
                blend_mode: studio_rig::ir::BlendMode::Normal,
                raw_blend_key: *b"norm",
                layer_id: Some(id),
                rgba,
            }
        };
        let psd = PsdDocument {
            width: 256,
            height: 256,
            layers: vec![
                make_square_layer("Layer_A", 140, 90, 48, 10),
                make_square_layer("Layer_B", 150, 100, 28, 11),
            ],
        };
        let psd_bytes = write_psd(&psd).unwrap();
        let imported = svc
            .import_psd(ImportPsdRequest {
                name: Some("无名图层测试".to_owned()),
                psd_base64: crate::midi_routes::base64_encode(&psd_bytes),
                preset_id: None,
            })
            .unwrap();
        assert_eq!(imported.layers[0].semantic, "unknown");
        assert_eq!(imported.layers[1].semantic, "unknown");
        assert!(imported.layers[1].mask_meshes.is_empty());

        // 通过 auto_rig overrides 将 mesh_01 指定为 eye_white (left)，mesh_02 指定为 eye_iris (left)
        let mut overrides = HashMap::new();
        overrides.insert(
            "mesh_01".to_owned(),
            LayerOverrideInput {
                semantic: Some("eye_white".to_owned()),
                side: Some("left".to_owned()),
                visible: Some(true),
            },
        );
        overrides.insert(
            "mesh_02".to_owned(),
            LayerOverrideInput {
                semantic: Some("eye_iris".to_owned()),
                side: Some("left".to_owned()),
                visible: Some(true),
            },
        );
        let rerigged = svc
            .auto_rig(
                &imported.id,
                AutoRigRequest {
                    preset_id: None,
                    overrides,
                },
            )
            .unwrap();
        assert_eq!(rerigged.layers[0].semantic, "eye_white_left");
        assert_eq!(rerigged.layers[0].side, "left");
        assert_eq!(rerigged.layers[1].semantic, "eye_iris_left");
        assert_eq!(rerigged.layers[1].side, "left");
        // 核心断言：auto_rig_from_layers 内部原生生成的自动遮罩与 Deformer 绑定真正生效！
        assert_eq!(
            rerigged.layers[1].mask_meshes,
            vec!["mesh_01".to_owned()],
            "eye_iris_left 必须由 auto_rig 自动绑定 eye_white_left 为 mask_meshes"
        );
        let doc = svc.load_document(&imported.id).unwrap();
        assert_eq!(
            doc.mesh_by_id("mesh_01").unwrap().parent_deformer_id.as_deref(),
            Some("def_eyes_root")
        );
        assert_eq!(
            doc.mesh_by_id("mesh_02").unwrap().parent_deformer_id.as_deref(),
            Some("def_eye_gaze")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn heavy_slot_semaphore_rejects_excess_concurrency_with_503_retryable() {
        let dir = std::env::temp_dir().join(format!("studio-rig-slots-{}", Uuid::new_v4()));
        let svc = RigService::open_at(&dir).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_HEAVY_RIG_JOBS {
            held.push(svc.try_acquire_heavy_slot().unwrap());
        }
        let err = svc.try_acquire_heavy_slot().unwrap_err();
        let http_err = map_rig_error(err, Uuid::new_v4());
        assert_eq!(http_err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(http_err.error.retryable);
        drop(held);
        assert!(svc.try_acquire_heavy_slot().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sniff_decompose_image_mime_accepts_png_jpeg_webp_only_and_sanitizes_cloud_warnings() {
        assert_eq!(
            sniff_decompose_image_mime(b"\x89PNG\r\n\x1a\n0000"),
            Some("image/png")
        );
        assert_eq!(
            sniff_decompose_image_mime(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("image/jpeg")
        );
        assert_eq!(
            sniff_decompose_image_mime(b"RIFF1234WEBP"),
            Some("image/webp")
        );
        assert_eq!(sniff_decompose_image_mime(b"GIF89a123456"), None);
        assert_eq!(sniff_decompose_image_mime(b"<svg></svg>"), None);

        // 基础 Bearer / sk- / query api_key= 形态
        let sk_val = format!("{}{}", "sk-test-mock-", "12345678");
        let kv_val = format!("{}{}", "abc12345", "6789");
        let sanitized = sanitize_cloud_warning_text(&format!(
            "upstream 401 Bearer synthetic-secret-value and {sk_val} api_key={kv_val}"
        ));
        assert!(!sanitized.contains("synthetic-secret-value"), "{sanitized}");
        assert!(!sanitized.contains(&sk_val), "{sanitized}");
        assert!(!sanitized.contains(&kv_val), "{sanitized}");
        assert!(sanitized.contains("[REDACTED]"), "{sanitized}");

        // JSON 引号形态（含 sk- 前缀与普通键值，分段拼接避免触发静态扫描）
        let json_sk_val = format!("{}{}", "sk-json-secret-", "99887766");
        let json_plain_val = format!("{}{}", "plainjsonval", "123456");
        let json_payload = format!(
            "{{\"api_key\":\"{json_sk_val}\",\"token\":\"{json_plain_val}\"}}"
        );
        let json_sanitized = sanitize_cloud_warning_text(&json_payload);
        assert!(!json_sanitized.contains(&json_sk_val), "{json_sanitized}");
        assert!(!json_sanitized.contains(&json_plain_val), "{json_sanitized}");
        assert!(json_sanitized.contains("[REDACTED]"), "{json_sanitized}");

        // x-goog-api-key（Google AIza 键与普通键）
        let goog_aiza = format!("{}{}", "AIzaSyD-MockKey", "1234567890");
        let goog_raw = format!("{}{}", "googplainkey", "987654");
        let goog_sanitized = sanitize_cloud_warning_text(&format!(
            "header x-goog-api-key: {goog_aiza} fallback x-goog-api-key:{goog_raw}"
        ));
        assert!(!goog_sanitized.contains(&goog_aiza), "{goog_sanitized}");
        assert!(!goog_sanitized.contains(&goog_raw), "{goog_sanitized}");
        assert!(goog_sanitized.contains("[REDACTED]"), "{goog_sanitized}");

        // 紧贴冒号 Authorization:Bearer 变体
        let tight_bearer_val = format!("{}{}", "tightBearerTok", "998877");
        let tight_sanitized = sanitize_cloud_warning_text(&format!(
            "Authorization:Bearer {tight_bearer_val} rejected"
        ));
        assert!(!tight_sanitized.contains(&tight_bearer_val), "{tight_sanitized}");
        assert!(tight_sanitized.contains("[REDACTED]"), "{tight_sanitized}");

        // URL userinfo（https://user:pass@host）
        let url_sanitized = sanitize_cloud_warning_text(
            "connect https://alice:hunter2pass99@relay.example.com/v1/edits failed",
        );
        assert!(!url_sanitized.contains("alice"), "{url_sanitized}");
        assert!(!url_sanitized.contains("hunter2pass99"), "{url_sanitized}");
        assert!(
            url_sanitized.contains("https://[REDACTED]@relay.example.com/v1/edits"),
            "{url_sanitized}"
        );

        // 空白折叠 + UTF-8 中文安全 180 字符截断 + 空串回退
        let long_cn = format!("  {}\n\t{}  ", "砚".repeat(100), "青".repeat(120));
        let truncated = sanitize_cloud_warning_text(&long_cn);
        assert_eq!(truncated.chars().count(), 180);
        assert!(!truncated.ends_with(' '));
        assert_eq!(
            sanitize_cloud_warning_text("   \n\t  "),
            "上游服务未返回详细原因"
        );
    }

    #[test]
    fn select_cloud_edit_target_prefers_sunburst_and_falls_back_gracefully() {
        let mut cap_edit = studio_api::ModelCapability {
            sizes: vec!["1024x1024".to_owned()],
            size_table: std::collections::BTreeMap::new(),
            supports_custom_size: true,
            qualities: Vec::new(),
            output_formats: vec!["png".to_owned()],
            gif_support: false,
            edit_support: true,
            edit_format: None,
            extra_body: None,
        };
        let mut cap_no_edit = cap_edit.clone();
        cap_no_edit.edit_support = false;

        let p_other = ProfileSummary {
            id: "alpha-provider".to_owned(),
            label: "Alpha".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            model: "other-edit".to_owned(),
            text_model: None,
            models: std::collections::BTreeMap::from([("other-edit".to_owned(), cap_edit.clone())]),
            credential_configured: true,
            model_options: vec!["other-edit".to_owned()],
            model_discovery_pending: false,
        };
        let p_sunburst = ProfileSummary {
            id: "relay-main".to_owned(),
            label: "Relay".to_owned(),
            provider: "openai-compat".to_owned(),
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            model: "gpt-image-2.6-sunburst".to_owned(),
            text_model: None,
            models: std::collections::BTreeMap::from([(
                "gpt-image-2.6-sunburst".to_owned(),
                cap_edit.clone(),
            )]),
            credential_configured: true,
            model_options: vec!["gpt-image-2.6-sunburst".to_owned()],
            model_discovery_pending: false,
        };
        cap_edit.edit_support = true;
        let p_no_cred = ProfileSummary {
            id: "unconfigured".to_owned(),
            label: "NoCred".to_owned(),
            provider: "openai".to_owned(),
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            model: "gpt-image-2.6-sunburst".to_owned(),
            text_model: None,
            models: std::collections::BTreeMap::from([(
                "gpt-image-2.6-sunburst".to_owned(),
                cap_edit,
            )]),
            credential_configured: false,
            model_options: Vec::new(),
            model_discovery_pending: false,
        };

        let (chosen, warn) = select_cloud_edit_target(&[p_other, p_no_cred.clone(), p_sunburst], None, None);
        assert!(warn.is_none());
        let target = chosen.expect("should pick sunburst");
        assert_eq!(target.profile_id, "relay-main");
        assert_eq!(target.model, "gpt-image-2.6-sunburst");
        assert!(target.supports_png);

        // 无配置密钥的渠道应优雅返回中文降级 warning
        let (none_target, none_warn) = select_cloud_edit_target(&[p_no_cred], None, None);
        assert!(none_target.is_none());
        assert!(none_warn.unwrap().contains("回退"));
    }

    #[tokio::test]
    async fn auto_rig_inner_enforces_heavy_slot_limit() {
        let dir = std::env::temp_dir().join(format!("studio-rig-autorig-slot-{}", Uuid::new_v4()));
        let svc = Arc::new(RigService::open_at(&dir).unwrap());
        let demo = svc.create_demo(CreateDemoRequest::default()).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_HEAVY_RIG_JOBS {
            held.push(svc.try_acquire_heavy_slot().unwrap());
        }
        let err = auto_rig_inner(svc.clone(), demo.id, AutoRigRequest::default(), Uuid::new_v4())
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.error.retryable);
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_decomposed_project_cleans_up_partial_dir_on_write_failure() {
        let dir = std::env::temp_dir().join(format!("studio-rig-cleanup-{}", Uuid::new_v4()));
        let svc = RigService::open_at(&dir).unwrap();
        let (mut doc, _, _) = studio_rig::create_demo_rig("写盘回滚测试", None).unwrap();
        // 人为制造超长纹理块名，使 source.png 与 source.psd 落盘后 write_soulrig_bytes 失败
        assert!(!doc.textures.is_empty());
        doc.textures[0].id = "t".repeat(70_000);

        let report = DecomposeReportDto {
            mode: "local_fast".to_owned(),
            width: 512,
            height: 640,
            had_transparent_bg: true,
            layer_count: 16,
            cloud_profile_used: None,
            cloud_model_used: None,
            cloud_hits: 0,
            cloud_fallbacks: 4,
            aux_reports: Vec::new(),
            warnings: Vec::new(),
        };
        let pdir = dir.join("rigs").join(&doc.id);
        assert!(!pdir.exists());

        let err = svc.persist_decomposed_project(&doc, b"\x89PNG\r\n\x1a\n", b"8BPS", &report);
        assert!(err.is_err(), "超长纹理块名应触发写盘失败");
        assert!(
            !pdir.exists(),
            "写盘中途失败后必须自动清理刚创建的半成品目录 {pdir:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_decompose_context_reads_min_align_ncc_from_decomposer_plugin() {
        let dir = std::env::temp_dir().join(format!("studio-rig-ncc-snap-{}", Uuid::new_v4()));
        let svc = RigService::open_at(&dir).unwrap();

        // 默认内置 soulrig-hybrid-decomposer 插件配置为 0.25
        let snap_default = svc.snapshot_decompose_context(None, None, None).unwrap();
        assert!((snap_default.min_align_ncc - 0.25).abs() < 1e-6);

        // 新增自定义 decomposer 插件设置 min_align_ncc = 0.62 并热加载验证透传
        let custom_dir = dir.join("rig-plugins").join("custom-strict-decomposer");
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(
            custom_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "custom-strict-decomposer",
                "name": "高阈值拆层器",
                "version": "1.0.0",
                "kind": "decomposer",
                "enabled": true,
                "description": "测试 min_align_ncc 读取",
                "config": {
                    "default_mode": "hybrid_cloud",
                    "max_dim": 768,
                    "min_align_ncc": 0.62,
                    "cloud_slots": ["face_clean"]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        svc.reload_plugins().unwrap();

        let snap_custom = svc
            .snapshot_decompose_context(None, None, Some("custom-strict-decomposer"))
            .unwrap();
        assert!((snap_custom.min_align_ncc - 0.62).abs() < 1e-6);
        assert_eq!(snap_custom.default_max_dim, 768);
        assert_eq!(snap_custom.cloud_slots, vec!["face_clean".to_owned()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn decompose_image_rejects_out_of_range_target_max_dim_with_422() {
        let dir = std::env::temp_dir().join(format!("studio-rig-dim422-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());
        let valid_png_b64 = crate::midi_routes::base64_encode(b"\x89PNG\r\n\x1a\n0000");

        for bad_dim in [0u32, 128, 255, 2049, 4096] {
            let err = decompose_image_inner(
                rig.clone(),
                core.clone(),
                DecomposeImageRequest {
                    image_base64: Some(valid_png_b64.clone()),
                    mode: Some("local_fast".to_owned()),
                    target_max_dim: Some(bad_dim),
                    ..Default::default()
                },
                Uuid::new_v4(),
            )
            .await
            .expect_err("targetMaxDim 越界必须返回 422");
            assert_eq!(
                err.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "targetMaxDim={bad_dim} 应返回 422"
            );
            assert_eq!(err.error.code, ApiErrorCode::InvalidRequest);
        }

        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn decompose_image_releases_heavy_slot_during_stage2_cloud_io() {
        let dir = std::env::temp_dir().join(format!("studio-rig-stage2-slot-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());

        let (demo_doc, _, _) = studio_rig::create_demo_rig("信号量分段测试", None).unwrap();
        let evaluated = RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let demo_png = render_frame_png(&demo_doc, &evaluated, 512, 640, None).unwrap();
        let demo_b64 = crate::midi_routes::base64_encode(&demo_png);

        let stage2_entered = Arc::new(tokio::sync::Notify::new());
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);

        let entered_for_route = stage2_entered.clone();
        let reply_b64 = demo_b64.clone();
        let mock_app = Router::new().route(
            "/v1/images/edits",
            post(move |_body: axum::body::Bytes| {
                let entered = entered_for_route.clone();
                let mut rx = release_rx.clone();
                let b64 = reply_b64.clone();
                async move {
                    entered.notify_one();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        rx.wait_for(|&go| go),
                    )
                    .await;
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "data": [{ "b64_json": b64 }] })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let mock_cred = format!("{}{}", "sk-stage2-slot-", "mock-key-12345");
        core.upsert_profile(
            "gpt-image-2.6-sunburst",
            studio_api::ProfileUpsertRequest {
                label: "Stage2 Slot Mock".into(),
                provider: "openai-compat".into(),
                base_url: format!("http://{addr}/v1"),
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: serde_json::from_value(serde_json::json!({
                    "gpt-image-2.6-sunburst": {
                        "sizes": ["1024x1024"],
                        "sizeTable": {},
                        "supportsCustomSize": true,
                        "qualities": [],
                        "outputFormats": ["png"],
                        "gifSupport": false,
                        "editSupport": true,
                        "extraBody": null
                    }
                }))
                .unwrap(),
            },
        )
        .unwrap();
        core.store_provider_credential("gpt-image-2.6-sunburst", &mock_cred)
            .unwrap();

        let rig_task = rig.clone();
        let core_task = core.clone();
        let decompose_handle = tokio::spawn(async move {
            decompose_image_inner(
                rig_task,
                core_task,
                DecomposeImageRequest {
                    name: Some("Stage2 释放许可角色".to_owned()),
                    image_base64: Some(demo_b64),
                    mode: Some("hybrid_cloud".to_owned()),
                    target_max_dim: Some(512),
                    ..Default::default()
                },
                Uuid::new_v4(),
            )
            .await
        });

        // 等到 Stage 2 云端 HTTP 请求已经发出，证明 Stage 1 已返回
        tokio::time::timeout(Duration::from_secs(10), stage2_entered.notified())
            .await
            .expect("Stage 2 云端请求应在 10s 内触发");

        // 核心断言：Stage 2 网络等待期间必须占 0 个 heavy_slots，外部应能拿满全部并发许可
        let mut all_slots = Vec::new();
        for idx in 0..MAX_CONCURRENT_HEAVY_RIG_JOBS {
            let permit = rig.try_acquire_heavy_slot().unwrap_or_else(|e| {
                panic!("Stage 2 期间第 {idx} 个 heavy_slot 不应被占用：{e}")
            });
            all_slots.push(permit);
        }
        drop(all_slots);

        // 放行 Stage 2 云端响应并等待 Stage 3 完成
        let _ = release_tx.send(true);
        let outcome = decompose_handle
            .await
            .expect("decompose task join")
            .expect("decompose_image_inner must succeed");
        assert!(outcome.decompose_report.cloud_hits >= 3);
        assert!(
            core.gallery_recent(32, None).unwrap().items.is_empty(),
            "端云拆层临时调用不得污染作品图库"
        );
        assert!(!dir.join("assets").exists(), "端云拆层不得写出中间资产文件");

        mock_server.abort();
        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rig_v2_motions_list_and_render_motion_gif_single_and_reel() {
        let dir = std::env::temp_dir().join(format!("soulrig_v2_motions_{}", Uuid::new_v4()));
        let _ = fs::create_dir_all(&dir);
        let core = Arc::new(StudioCore::open_at(&dir).unwrap());
        let rig = Arc::new(RigService::open_at(&dir).unwrap());
        let demo = rig
            .create_demo(CreateDemoRequest {
                name: Some("动作测试角色".to_owned()),
                preset_id: None,
            })
            .unwrap();

        let listed = rig.list_motions();
        assert_eq!(listed.motions.len(), 13);
        assert!(listed.motions.iter().any(|m| m.id == "wave_hello"));
        assert!(listed.motions.iter().any(|m| m.id == "butterfly_twirl"));
        assert!(listed.motions.iter().any(|m| m.id == "heart_hands"));
        assert!(listed.motions.iter().any(|m| m.id == "point_explain"));
        assert!(listed.motions.iter().any(|m| m.id == "gentle_stretch"));

        // 1. 模拟 yanqing-sanctuary 同时传入 motion 与 motionId（不能触发 duplicate field 错误）
        let parsed: RenderMotionGifRequest = serde_json::from_value(serde_json::json!({
            "motion": "wave_hello",
            "motionId": "wave_hello",
            "width": 128,
            "height": 160,
            "fps": 8,
            "frames": 24,
            "maxBytes": 2_000_000
        }))
        .expect("must accept both motion and motionId");
        let (single_resp, single_bytes) = render_motion_gif_inner(
            rig.clone(),
            core.clone(),
            demo.id.clone(),
            parsed,
            Uuid::new_v4(),
        )
        .await
        .expect("single motion gif should succeed");
        assert!(single_bytes.starts_with(b"GIF89a"));
        assert_eq!(single_resp.motion_ids, vec!["wave_hello".to_owned()]);
        assert!(single_resp.gif_base64.is_some());
        assert!(Path::new(&single_resp.saved_path).is_file());

        // 2. 多动作串烧
        let reel_req = RenderMotionGifRequest {
            motion_ids: Some(vec!["wave_hello".into(), "wink_playful".into()]),
            width: Some(128),
            height: Some(160),
            fps: Some(8),
            include_base64: Some(false),
            ..Default::default()
        };
        let (reel_resp, reel_bytes) = render_motion_gif_inner(
            rig.clone(),
            core.clone(),
            demo.id.clone(),
            reel_req,
            Uuid::new_v4(),
        )
        .await
        .expect("reel gif should succeed");
        assert!(reel_bytes.starts_with(b"GIF89a"));
        assert_eq!(reel_resp.motion_ids.len(), 2);
        assert!(reel_resp.gif_base64.is_none());

        // 3. 非法动作 ID 与超长串烧拒绝
        let err_unknown = rig.render_motion_gif_to_disk(
            &demo.id,
            &RenderMotionGifRequest {
                motion_id: Some("nonexistent_dance".into()),
                ..Default::default()
            },
            &core,
        );
        assert!(matches!(err_unknown, Err(RigServiceError::InvalidRequest(_))));

        let err_too_many = rig.render_motion_gif_to_disk(
            &demo.id,
            &RenderMotionGifRequest {
                motion_ids: Some(vec!["wave_hello".into(); 7]),
                ..Default::default()
            },
            &core,
        );
        assert!(matches!(err_too_many, Err(RigServiceError::InvalidRequest(_))));

        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rigs_plugins_alias_loads_seethrough_v3_and_industrial_v3_degrades_gracefully() {
        let dir = std::env::temp_dir().join(format!("soulrig_v3_degrade_{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("rigs").join("plugins").join("seethrough-industrial-v3"))
            .unwrap();
        // 写入与生产环境同构但指向不存在 checkpoint 的 seethrough-industrial-v3 插件
        let missing_ckpt = dir.join("missing_sam_checkpoint.pt");
        fs::write(
            dir.join("rigs")
                .join("plugins")
                .join("seethrough-industrial-v3")
                .join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "seethrough-industrial-v3",
                "name": "See-through + 云端多Provider 31层 Live2D 工业拆件引擎 v3",
                "version": "3.0.0",
                "kind": "decomposer",
                "enabled": true,
                "description": "测试工业 v3 插件加载与优雅降级",
                "config": {
                    "default_mode": "industrial_v3",
                    "industrial_engine": "seethrough_cloud_v3",
                    "default_max_dim": 1536,
                    "min_align_ncc": 0.45,
                    "cloud_slots": [
                        "hair_back_complete",
                        "head_clean_base",
                        "torso_armless_clean",
                        "sclera_openmouth",
                        "front_side_hair"
                    ],
                    "sam_checkpoint": missing_ckpt.to_string_lossy()
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());

        // 1. 验证 GET /api/v1/rigs/plugins 路由可正常列出 seethrough-industrial-v3
        let list = rig.list_plugins().unwrap();
        assert!(
            list.plugins.iter().any(|p| p.id == "seethrough-industrial-v3"),
            "seethrough-industrial-v3 应通过 rigs/plugins 兼容目录加载成功"
        );
        let route_state = RigRouteState {
            core: core.clone(),
            rig: rig.clone(),
            video: None,
            activity: Arc::new(AgentActivityLog::new()),
        };
        let app = router_with_state(route_state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let http_resp = {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let req = format!(
                "GET /api/v1/rigs/plugins HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer mock-api-token\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).await.unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        };
        srv.abort();
        assert!(
            http_resp.starts_with("HTTP/1.1 200 OK"),
            "GET /api/v1/rigs/plugins 应返回 200 OK，实际: {http_resp}"
        );
        assert!(
            http_resp.contains("seethrough-industrial-v3"),
            "GET /api/v1/rigs/plugins 响应应包含 seethrough-industrial-v3"
        );

        // 2. 验证 mode=industrial_v3 缺失 SAM checkpoint 时优雅降级到 hybrid_cloud（不崩溃，附带清晰诊断 warning）
        let (demo_doc, _, _) = studio_rig::create_demo_rig("工业降级测试", None).unwrap();
        let evaluated = RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let demo_png = render_frame_png(&demo_doc, &evaluated, 512, 640, None).unwrap();
        let demo_b64 = crate::midi_routes::base64_encode(&demo_png);

        let outcome = decompose_image_inner(
            rig.clone(),
            core.clone(),
            DecomposeImageRequest {
                name: Some("工业降级角色".to_owned()),
                image_base64: Some(demo_b64),
                mode: Some("industrial_v3".to_owned()),
                target_max_dim: Some(512),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("missing SAM checkpoint must gracefully degrade instead of crashing");

        assert_eq!(outcome.decompose_report.mode, "hybrid_cloud");
        assert!(
            outcome
                .decompose_report
                .warnings
                .iter()
                .any(|w| w.contains("工业 31 层 v3") && w.contains("降级")),
            "降级诊断应写入 warnings: {:?}",
            outcome.decompose_report.warnings
        );
        assert!(outcome.project.stats.layer_count >= 16);

        // 3. list_projects 不应把 rigs/plugins 或 _industrial_jobs 当成工程
        let projects = rig.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, outcome.project.id);

        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn industrial_v3_end_to_end_with_mock_cloud_and_python_produces_psd_and_soulrig() {
        let Ok(python_exe) = std::env::var("SEETHROUGH_PYTHON")
            .ok()
            .and_then(|p| validate_python_executable(&p).ok())
            .or_else(|| validate_python_executable("python").ok())
            .or_else(|| validate_python_executable("python3").ok())
            .ok_or(())
        else {
            return;
        };

        let dir = std::env::temp_dir().join(format!("soulrig_v3_e2e_{}", Uuid::new_v4()));
        let plugin_dir = dir
            .join("rigs")
            .join("plugins")
            .join("seethrough-industrial-v3");
        fs::create_dir_all(&plugin_dir).unwrap();

        let fake_ckpt = dir.join("fake_checkpoint.pt");
        fs::write(&fake_ckpt, b"fake-ckpt").unwrap();

        // 轻量 Mock Python 脚本：校验 --plates-dir 内 00_master + 5 张底板与 --ckpt 参数，并产出标准 layers_manifest.json + layers/*.png
        let mock_script = dir.join("mock_industrial_decomposer.py");
        let py_src = r#"import argparse, json, os, shutil
ap = argparse.ArgumentParser()
ap.add_argument("--plates-dir", required=True)
ap.add_argument("--out-dir", required=True)
ap.add_argument("--ckpt", required=True)
args = ap.parse_args()
expected = [
    "00_master.png",
    "01_hair_back.png",
    "02_head_clean_base.png",
    "03_torso_armless_clean.png",
    "04_sclera_openmouth.png",
    "05_front_side_hair.png",
]
for fn in expected:
    p = os.path.join(args.plates_dir, fn)
    if not os.path.isfile(p):
        raise SystemExit(f"missing plate {fn}")
if not os.path.isfile(args.ckpt):
    raise SystemExit("missing ckpt")
layers_dir = os.path.join(args.out_dir, "layers")
os.makedirs(layers_dir, exist_ok=True)
master = os.path.join(args.plates_dir, "00_master.png")
layer_names = [
    ("Hair_Back", False),
    ("Body", False),
    ("Neck", False),
    ("Face", False),
    ("Eye_White_Left", False),
    ("Eye_Iris_Left", True),
    ("Eye_White_Right", False),
    ("Eye_Iris_Right", True),
    ("Mouth_Interior", False),
    ("Teeth", True),
    ("Mouth_Lip", False),
    ("Hair_Front", False),
]
entries = []
for idx, (name, clip) in enumerate(layer_names, start=1):
    fname = f"{idx:02d}_{name}.png"
    shutil.copy2(master, os.path.join(layers_dir, fname))
    entries.append({
        "index": idx,
        "name": name,
        "file": fname,
        "left": 0,
        "top": 0,
        "width": 128,
        "height": 128,
        "clipping": clip,
    })
manifest = {
    "schema": "soulrig.industrial_layers.v3",
    "width": 128,
    "height": 128,
    "alignments": {
        "head_clean_ecc": 0.92,
        "torso_clean_ecc": 0.90,
        "sclera_openmouth_ecc": 0.995,
        "bald_face_ecc": 0.94,
        "front_side_hair": {"sx": 1.0, "sy": 1.0, "tx": 0.5, "ty": -0.5, "score": 0.88},
        "hair_back": {"sx": 1.0, "sy": 1.0, "tx": -0.25, "ty": 0.25, "score": 0.86},
    },
    "layers": entries,
}
with open(os.path.join(args.out_dir, "layers_manifest.json"), "w", encoding="utf-8") as f:
    json.dump(manifest, f)
print("MOCK_INDUSTRIAL_V3_OK")
"#;
        fs::write(&mock_script, py_src).unwrap();

        fs::write(
            plugin_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "seethrough-industrial-v3",
                "name": "See-through 工业 31 层测试",
                "version": "3.0.0",
                "kind": "decomposer",
                "enabled": true,
                "config": {
                    "default_mode": "industrial_v3",
                    "industrial_engine": "seethrough_cloud_v3",
                    "default_max_dim": 2048,
                    "min_align_ncc": 0.45,
                    "cloud_slots": [
                        "hair_back_complete",
                        "head_clean_base",
                        "torso_armless_clean",
                        "sclera_openmouth",
                        "front_side_hair"
                    ],
                    "plate_prompts": {
                        "hair_back_complete": "OVERRIDE_BACK_HAIR_PROMPT_TOKEN"
                    },
                    "python_executable": python_exe.to_string_lossy(),
                    "decomposer_script": mock_script.to_string_lossy(),
                    "sam_checkpoint": fake_ckpt.to_string_lossy()
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());

        let (demo_doc, _, _) = studio_rig::create_demo_rig("工业端到端测试", None).unwrap();
        let evaluated = RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let sample_png = render_frame_png(&demo_doc, &evaluated, 128, 128, None).unwrap();
        let sample_b64 = crate::midi_routes::base64_encode(&sample_png);

        let seen_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = seen_bodies.clone();
        let reply_b64 = sample_b64.clone();
        let mock_app = Router::new().route(
            "/v1/images/edits",
            post(move |body: axum::body::Bytes| {
                let seen = seen_clone.clone();
                let b64 = reply_b64.clone();
                async move {
                    if let Ok(mut guard) = seen.lock() {
                        guard.push(String::from_utf8_lossy(&body).into_owned());
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "data": [{ "b64_json": b64 }] })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let mock_cred = format!("{}{}", "sk-ind-v3-", "mock-key-99999");
        core.upsert_profile(
            "hot-swap-provider",
            studio_api::ProfileUpsertRequest {
                label: "HotSwap Cloud".into(),
                provider: "openai-compat".into(),
                base_url: format!("http://{addr}/v1"),
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: serde_json::from_value(serde_json::json!({
                    "gpt-image-2.6-sunburst": {
                        "sizes": ["1024x1024"],
                        "sizeTable": {},
                        "supportsCustomSize": true,
                        "qualities": [],
                        "outputFormats": ["png"],
                        "gifSupport": false,
                        "editSupport": true,
                        "extraBody": null
                    }
                }))
                .unwrap(),
            },
        )
        .unwrap();
        core.store_provider_credential("hot-swap-provider", &mock_cred)
            .unwrap();

        let outcome = decompose_image_inner(
            rig.clone(),
            core.clone(),
            DecomposeImageRequest {
                name: Some("工业31层实测角色".to_owned()),
                image_base64: Some(sample_b64),
                mode: Some("industrial_v3".to_owned()),
                profile_id: Some("hot-swap-provider".to_owned()),
                model: Some("gpt-image-2.6-sunburst".to_owned()),
                target_max_dim: Some(2048),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("industrial_v3 pipeline must succeed end-to-end");

        assert_eq!(outcome.decompose_report.mode, "industrial_v3");
        assert_eq!(outcome.decompose_report.layer_count, 12);
        assert_eq!(
            outcome.decompose_report.cloud_profile_used.as_deref(),
            Some("hot-swap-provider")
        );
        assert_eq!(
            outcome.decompose_report.cloud_model_used.as_deref(),
            Some("gpt-image-2.6-sunburst")
        );
        assert_eq!(outcome.decompose_report.aux_reports.len(), 5);
        assert!(outcome.decompose_report.warnings.is_empty());

        // 确认 5 路底板全部发起，且插件 prompt 覆盖真正送达云端
        let bodies = seen_bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 5, "must dispatch exactly 5 industrial plates");
        assert!(
            bodies.iter().any(|b| b.contains("OVERRIDE_BACK_HAIR_PROMPT_TOKEN")),
            "plugin plate_prompts override must take effect"
        );

        // 验证工程目录落盘完整：source.psd + model.soulrig + decompose_report.json，且临时 _industrial_jobs 作业已清理
        let pdir = dir.join("rigs").join(&outcome.project.id);
        assert!(pdir.join("source.psd").is_file());
        assert!(pdir.join("model.soulrig").is_file());
        assert!(pdir.join("decompose_report.json").is_file());
        let doc = rig.load_document(&outcome.project.id).unwrap();
        assert_eq!(
            doc.metadata.get("generator").and_then(|v| v.as_str()),
            Some("studio-rig.autorig.v4")
        );
        assert!(
            doc.deformers.iter().any(|d| d.id == "def_neck_follow"),
            "industrial v3 rig must include def_neck_follow"
        );

        mock_server.abort();
        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn industrial_v3_security_rejects_non_python_parent_traversal_and_reserved_delete_targets() {
        let dir = std::env::temp_dir().join(format!("rig_v3_sec_hardening_{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let rig = RigService::open_at(&dir).unwrap();

        // 1. 严格 Python 白名单与 '..' 拦截（即使目标文件存在）
        let fake_mshta = dir.join("mshta.exe");
        fs::write(&fake_mshta, b"MZ").unwrap();
        let err_mshta = validate_python_executable(fake_mshta.to_str().unwrap()).unwrap_err();
        assert!(err_mshta.contains("非白名单"), "{err_mshta}");

        let err_cmd = validate_python_executable("cmd.exe").unwrap_err();
        assert!(err_cmd.contains("非白名单"), "{err_cmd}");

        let nested = dir.join("sub");
        fs::create_dir_all(&nested).unwrap();
        let fake_py = dir.join("python.exe");
        fs::write(&fake_py, b"MZ").unwrap();
        let parent_py = format!("{}\\..\\python.exe", nested.display());
        let err_parent_py = validate_python_executable(&parent_py).unwrap_err();
        assert!(err_parent_py.contains(".."), "{err_parent_py}");

        let fake_script = dir.join("run.py");
        fs::write(&fake_script, b"print('ok')").unwrap();
        let parent_script = format!("{}\\..\\run.py", nested.display());
        let err_parent_script =
            validate_regular_tool_file(&parent_script, "script", Some("py")).unwrap_err();
        assert!(err_parent_script.contains(".."), "{err_parent_script}");

        let fake_ckpt = dir.join("ckpt.pt");
        fs::write(&fake_ckpt, b"pt").unwrap();
        let parent_ckpt = format!("{}\\..\\ckpt.pt", nested.display());
        let err_parent_ckpt =
            validate_regular_tool_file(&parent_ckpt, "ckpt", None).unwrap_err();
        assert!(err_parent_ckpt.contains(".."), "{err_parent_ckpt}");

        // 2. 禁止删除或访问保留目录 `plugins`、`_industrial_jobs` 及所有 `_` 前缀目录
        let plugins_dir = dir.join("rigs").join("plugins");
        let jobs_dir = dir.join("rigs").join("_industrial_jobs");
        let hidden_dir = dir.join("rigs").join("_internal_cache");
        let non_project_dir = dir.join("rigs").join("arbitrary-dir");
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::create_dir_all(&jobs_dir).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();
        fs::create_dir_all(&non_project_dir).unwrap();
        fs::write(plugins_dir.join("keep.txt"), b"keep").unwrap();
        fs::write(jobs_dir.join("keep.txt"), b"keep").unwrap();
        fs::write(non_project_dir.join("keep.txt"), b"keep").unwrap();

        for reserved in ["plugins", "PLUGINS", "_industrial_jobs", "_internal_cache"] {
            assert!(
                validate_project_id(reserved).is_err(),
                "reserved id '{reserved}' must be rejected"
            );
            assert!(
                rig.project_dir(reserved).is_err(),
                "project_dir('{reserved}') must fail"
            );
            assert!(
                rig.delete_project(reserved).is_err(),
                "delete_project('{reserved}') must fail"
            );
        }
        assert!(plugins_dir.join("keep.txt").is_file(), "plugins dir must remain intact");
        assert!(jobs_dir.join("keep.txt").is_file(), "_industrial_jobs dir must remain intact");

        // 3. 即使名称非保留，缺少 model.soulrig 且缺少 meta.json 的任意目录也不允许 delete_project 删除
        let err_non_proj = rig.delete_project("arbitrary-dir").unwrap_err();
        assert!(
            matches!(err_non_proj, RigServiceError::InvalidRequest(_)),
            "unexpected error: {err_non_proj:?}"
        );
        assert!(
            non_project_dir.join("keep.txt").is_file(),
            "non-project dir must not be deleted"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn render_frame_and_motion_gif_support_v4_motions_and_ambient_presets() {
        let dir = std::env::temp_dir().join(format!("soulrig_v4_ambient_{}", Uuid::new_v4()));
        let _ = fs::create_dir_all(&dir);
        let core = Arc::new(StudioCore::open_at(&dir).unwrap());
        let rig = Arc::new(RigService::open_at(&dir).unwrap());
        let demo = rig
            .create_demo(CreateDemoRequest {
                name: Some("SoulRig v4 环境光与动作测试".to_owned()),
                preset_id: None,
            })
            .unwrap();

        // 1. render-frame 支持全部 4 档环境光预设并产出合法 PNG
        for preset in ["natural", "moonlight", "cyan_morning", "obsidian_cool"] {
            let png = rig
                .render_frame_png_bytes(
                    &demo.id,
                    &RenderFrameRequest {
                        width: Some(128),
                        height: Some(160),
                        transparent: Some(true),
                        ambient_preset: Some(preset.to_owned()),
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|e| panic!("render-frame with ambientPreset={preset} failed: {e}"));
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        }

        let bad_frame = rig.render_frame_png_bytes(
            &demo.id,
            &RenderFrameRequest {
                ambient_preset: Some("neon_invalid".to_owned()),
                ..Default::default()
            },
        );
        assert!(matches!(bad_frame, Err(RigServiceError::InvalidRequest(_))));

        // 2. render-motion-gif 支持新增 v4 动作 heart_hands / point_explain / gentle_stretch + ambientPreset + 24fps 高清规格
        let (resp, gif_bytes) = render_motion_gif_inner(
            rig.clone(),
            core.clone(),
            demo.id.clone(),
            RenderMotionGifRequest {
                motion_id: Some("heart_hands".to_owned()),
                width: Some(192),
                height: Some(256),
                fps: Some(24),
                ambient_preset: Some("moonlight".to_owned()),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("v4 heart_hands moonlight gif must succeed");
        assert!(gif_bytes.starts_with(b"GIF89a"));
        assert_eq!(resp.motion_ids, vec!["heart_hands".to_owned()]);
        assert_eq!(resp.fps, 24);
        assert!(resp.gif_base64.is_some());

        let (reel_resp, reel_bytes) = render_motion_gif_inner(
            rig.clone(),
            core.clone(),
            demo.id.clone(),
            RenderMotionGifRequest {
                motion_ids: Some(vec!["point_explain".into(), "gentle_stretch".into()]),
                width: Some(128),
                height: Some(160),
                fps: Some(12),
                ambient_preset: Some("cyan_morning".to_owned()),
                include_base64: Some(false),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("v4 reel with ambientPreset must succeed");
        assert!(reel_bytes.starts_with(b"GIF89a"));
        assert_eq!(
            reel_resp.motion_ids,
            vec!["point_explain".to_owned(), "gentle_stretch".to_owned()]
        );

        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn industrial_v4_auto_discovers_v4_script_and_degrades_gracefully() {
        let dir = std::env::temp_dir().join(format!("soulrig_v4_ind_{}", Uuid::new_v4()));
        let plugin_dir = dir
            .join("rigs")
            .join("plugins")
            .join("soulrig-industrial-v4");
        fs::create_dir_all(&plugin_dir).unwrap();

        let missing_ckpt = dir.join("missing_v4_ckpt.pt");
        fs::write(
            plugin_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "soulrig-industrial-v4",
                "name": "SoulRig v4 工业 60-80 层拆件引擎",
                "version": "4.0.0",
                "kind": "decomposer",
                "enabled": true,
                "config": {
                    "industrial_engine": "soulrig_v4",
                    "default_max_dim": 1536,
                    "sam_checkpoint": missing_ckpt.to_string_lossy()
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "mock-api-token", "mock-admin-token")
                .unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());
        assert!(
            rig.list_plugins()
                .unwrap()
                .plugins
                .iter()
                .any(|p| p.id == "soulrig-industrial-v4"),
            "soulrig-industrial-v4 must pass studio-rig manifest validation and load cleanly"
        );
        let (demo_doc, _, _) = studio_rig::create_demo_rig("v4工业降级测试", None).unwrap();
        let evaluated = RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let sample_png = render_frame_png(&demo_doc, &evaluated, 128, 128, None).unwrap();
        let sample_b64 = crate::midi_routes::base64_encode(&sample_png);

        // 1. 缺少 v4 脚本时优雅降级为 hybrid_cloud 并带 v4 诊断
        let degraded = decompose_image_inner(
            rig.clone(),
            core.clone(),
            DecomposeImageRequest {
                name: Some("v4降级角色".to_owned()),
                image_base64: Some(sample_b64.clone()),
                mode: Some("industrial_v4".to_owned()),
                target_max_dim: Some(512),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("missing v4 script must degrade gracefully");
        assert_eq!(degraded.decompose_report.mode, "hybrid_cloud");
        assert!(
            degraded
                .decompose_report
                .warnings
                .iter()
                .any(|w| w.contains("工业 60-80 层 v4") && w.contains("降级")),
            "warnings: {:?}",
            degraded.decompose_report.warnings
        );

        // 2. 在插件目录放置 soulrig_v4_industrial_decomposer.py，自动探测并端到端产出 industrial_v4
        let Ok(python_exe) = std::env::var("SEETHROUGH_PYTHON")
            .ok()
            .and_then(|p| validate_python_executable(&p).ok())
            .or_else(|| validate_python_executable("python").ok())
            .or_else(|| validate_python_executable("python3").ok())
            .ok_or(())
        else {
            drop(rig);
            drop(core);
            let _ = fs::remove_dir_all(&dir);
            return;
        };

        let fake_ckpt = dir.join("fake_v4_ckpt.pt");
        fs::write(&fake_ckpt, b"ckpt").unwrap();
        let auto_v4_script = plugin_dir.join("soulrig_v4_industrial_decomposer.py");
        fs::write(
            &auto_v4_script,
            r#"import argparse, json, os, shutil
ap = argparse.ArgumentParser()
ap.add_argument("--plates-dir", required=True)
ap.add_argument("--out-dir", required=True)
ap.add_argument("--ckpt", required=True)
args = ap.parse_args()
layers_dir = os.path.join(args.out_dir, "layers")
os.makedirs(layers_dir, exist_ok=True)
master = os.path.join(args.plates_dir, "00_master.png")
names = ["Hair_Back", "Body", "Neck", "Face", "Hand_L_Gesture_0", "Hand_L_Gesture_2", "Hair_Front"]
entries = []
for i, n in enumerate(names, start=1):
    fn = f"{i:02d}_{n}.png"
    shutil.copy2(master, os.path.join(layers_dir, fn))
    entries.append({"index": i, "name": n, "file": fn, "left": 0, "top": 0, "width": 128, "height": 128, "clipping": False})
with open(os.path.join(args.out_dir, "layers_manifest.json"), "w", encoding="utf-8") as f:
    json.dump({"schema": "soulrig.industrial_layers.v4", "width": 128, "height": 128, "layers": entries}, f)
"#,
        )
        .unwrap();

        fs::write(
            plugin_dir.join("plugin.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "id": "soulrig-industrial-v4",
                "name": "SoulRig v4 工业 60-80 层拆件引擎",
                "version": "4.0.0",
                "kind": "decomposer",
                "enabled": true,
                "config": {
                    "industrial_engine": "soulrig_v4",
                    "python_executable": python_exe.to_string_lossy(),
                    "sam_checkpoint": fake_ckpt.to_string_lossy()
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let reload = rig.reload_plugins().unwrap();
        assert!(
            reload.report.errors.is_empty(),
            "reload errors: {:?}",
            reload.report.errors
        );

        let reply_b64 = sample_b64.clone();
        let mock_app = Router::new().route(
            "/v1/images/edits",
            post(move |_body: axum::body::Bytes| {
                let b64 = reply_b64.clone();
                async move {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "data": [{ "b64_json": b64 }] })),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let mock_cred = format!("{}{}", "sk-ind-v4-", "mock-key-88888");
        core.upsert_profile(
            "hot-swap-v4",
            studio_api::ProfileUpsertRequest {
                label: "HotSwap v4".into(),
                provider: "openai-compat".into(),
                base_url: format!("http://{addr}/v1"),
                model: "gpt-image-2.6-sunburst".into(),
                text_model: None,
                models: serde_json::from_value(serde_json::json!({
                    "gpt-image-2.6-sunburst": {
                        "sizes": ["1024x1024"],
                        "sizeTable": {},
                        "supportsCustomSize": true,
                        "qualities": [],
                        "outputFormats": ["png"],
                        "gifSupport": false,
                        "editSupport": true,
                        "extraBody": null
                    }
                }))
                .unwrap(),
            },
        )
        .unwrap();
        core.store_provider_credential("hot-swap-v4", &mock_cred).unwrap();

        let v4_ok = decompose_image_inner(
            rig.clone(),
            core.clone(),
            DecomposeImageRequest {
                name: Some("工业v4实测角色".to_owned()),
                image_base64: Some(sample_b64),
                mode: Some("industrial_v4".to_owned()),
                profile_id: Some("hot-swap-v4".to_owned()),
                model: Some("gpt-image-2.6-sunburst".to_owned()),
                target_max_dim: Some(512),
                ..Default::default()
            },
            Uuid::new_v4(),
        )
        .await
        .expect("industrial_v4 auto-discovery e2e must succeed");
        assert_eq!(
            v4_ok.decompose_report.mode,
            "industrial_v4",
            "unexpected fallback warnings: {:?}",
            v4_ok.decompose_report.warnings
        );
        assert_eq!(v4_ok.decompose_report.layer_count, 7);

        mock_server.abort();
        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn microrig_build_and_avloop_push_stage_routes_work_end_to_end() {
        let dir = std::env::temp_dir().join(format!("studio-rig-v43-e2e-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let core = Arc::new(
            StudioCore::open_at_with_test_tokens(&dir, "test-token-43", "admin-token-43").unwrap(),
        );
        let rig = Arc::new(RigService::open_at(&dir).unwrap());
        let state = RigRouterInnerState {
            inner: RigRouteState {
                core: core.clone(),
                rig: rig.clone(),
                video: None,
                activity: Arc::new(AgentActivityLog::new()),
            },
            source: "unit-test",
        };

        let (demo_doc, _, _) = studio_rig::create_demo_rig("微动e2e基准角色", None).unwrap();
        let evaluated = RigRuntime::evaluate_with_params(
            &demo_doc,
            &demo_doc.default_param_map(),
            Vec::new(),
        );
        let sample_png = render_frame_png(&demo_doc, &evaluated, 160, 200, None).unwrap();
        let sample_b64 = base64_encode(&sample_png);

        let Json(build_env) = microrig_build_handler(
            State(state.clone()),
            HeaderMap::new(),
            Json(MicroRigBuildRequest {
                name: Some("砚青微动门禁测试".to_owned()),
                image_base64: Some(sample_b64),
                image_path: None,
                preset_id: None,
                decontaminate_edges: true,
                output_dir: None,
            }),
        )
        .await
        .expect("microrig_build_handler should succeed");

        let layer_count = build_env.data.receipt.layer_count;
        let psnr_db = build_env.data.receipt.qc.psnr_db;
        assert!((12..=18).contains(&layer_count));
        assert!(psnr_db >= 38.0, "expected PSNR >= 38.0 dB, got {psnr_db}");
        assert!(build_env.data.receipt.qc.passed_gate);

        // 验证工位 ② 舞台推送路由
        let fake_bundle = dir.join("mock_stage.avloop");
        fs::create_dir_all(&fake_bundle).unwrap();
        fs::write(
            fake_bundle.join("stage_loop.json"),
            br#"{"schema":"agentsoul.avloop.v1"}"#,
        )
        .unwrap();
        fs::write(fake_bundle.join("loop.mp4"), b"mp4data").unwrap();
        fs::write(fake_bundle.join("poster.png"), &sample_png).unwrap();
        let target_stage = dir.join("stage-out");

        let Json(push_env) = avloop_push_stage_handler(
            State(state),
            HeaderMap::new(),
            Json(AvLoopPushStageRequest {
                bundle_dir: fake_bundle.to_string_lossy().into_owned(),
                target_stage_dir: Some(target_stage.to_string_lossy().into_owned()),
            }),
        )
        .await
        .expect("avloop_push_stage_handler should succeed");
        assert_eq!(push_env.data.copied_files.len(), 3);
        assert!(target_stage.join("mock_stage.avloop").join("loop.mp4").is_file());
        assert!(target_stage.join("active_stage_loop.json").is_file());

        drop(rig);
        drop(core);
        let _ = fs::remove_dir_all(&dir);
    }
}
