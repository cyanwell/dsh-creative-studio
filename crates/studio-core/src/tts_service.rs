//! 双模式 TTS 配音（ElevenLabs 兼容 / OpenAI Speech / Windows SAPI 离线语音）
//! 与智能字幕自动打轴引擎。
//!
//! 安全边界：
//! 1. 外部端点仅允许 HTTPS，HTTP 仅放行本机回环（localhost / 127.0.0.0/8 / ::1）；
//! 2. 禁止自动跟随 HTTP 重定向，防止把 API Key 带到跨源地址；
//! 3. 所有上游错误与请求调试输出均经过脱敏，绝不暴露 API Key；
//! 4. Windows SAPI 通道通过临时 UTF-8 文件 + 环境变量传参，绝不将用户文本拼入脚本，
//!    并启用 `CREATE_NO_WINDOW` 彻底无黑框。

use crate::redact::redact_secrets;
use crate::ssrf_download::is_public_ip;
use crate::video_hw::apply_no_window;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use studio_api::VideoTextOverlay;
use thiserror::Error;
use uuid::Uuid;

const DEFAULT_ELEVENLABS_MODEL: &str = "eleven_multilingual_v2";
const DEFAULT_OPENAI_SPEECH_MODEL: &str = "tts-1";
const DEFAULT_OPENAI_VOICE: &str = "alloy";
const MAX_URL_BYTES: usize = 2048;
const MAX_SCRIPT_CHARS: usize = 10_000;
const MAX_VOICES_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_AUDIO_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SUBTITLE_MAX_CHARS: usize = 26;
#[cfg(windows)]
const SAPI_TIMEOUT_MS: u64 = 60_000;
const FFPROBE_TIMEOUT_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TtsProviderKind {
    ElevenLabsCompat,
    OpenAiSpeech,
    WindowsSapi,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoiceInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TtsSynthesizeRequest {
    pub provider: TtsProviderKind,
    pub text: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub voice_name: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub speed: Option<f32>,
    #[serde(default)]
    pub stability: Option<f32>,
    #[serde(default)]
    pub similarity_boost: Option<f32>,
}

impl fmt::Debug for TtsSynthesizeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TtsSynthesizeRequest")
            .field("provider", &self.provider)
            .field("text_chars", &self.text.chars().count())
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("voice_id", &self.voice_id)
            .field("voice_name", &self.voice_name)
            .field("model_id", &self.model_id)
            .field("speed", &self.speed)
            .field("stability", &self.stability)
            .field("similarity_boost", &self.similarity_boost)
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TtsSynthesizeResult {
    pub audio_bytes: Vec<u8>,
    pub extension: String,
    pub mime_type: String,
    pub duration_ms: u64,
    pub resolved_voice_id: String,
    pub aligned_overlays: Vec<VideoTextOverlay>,
}

#[derive(Debug, Error)]
pub enum TtsError {
    #[error("Invalid TTS request: {0}")]
    InvalidRequest(String),
    #[error("TTS upstream error: {0}")]
    Upstream(String),
    #[error("TTS provider is unavailable: {0}")]
    Unavailable(String),
    #[error("TTS I/O error: {0}")]
    Io(#[from] std::io::Error),
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ─────────────────────────── URL 安全边界与客户端 ───────────────────────────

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

fn validate_tts_base_url(raw: &str) -> Result<reqwest::Url, TtsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TtsError::InvalidRequest("TTS base_url 不能为空".into()));
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err(TtsError::InvalidRequest(format!(
            "TTS base_url 超过 {MAX_URL_BYTES} 字节限制"
        )));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(TtsError::InvalidRequest(
            "TTS base_url 不得包含空白或控制字符".into(),
        ));
    }

    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| TtsError::InvalidRequest("TTS base_url 不是合法 URL".into()))?;
    let Some(host_str) = url.host_str() else {
        return Err(TtsError::InvalidRequest(
            "TTS base_url 必须包含有效主机名".into(),
        ));
    };
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(TtsError::InvalidRequest(
            "TTS base_url 不得包含凭据或 #片段".into(),
        ));
    }

    let bare_host = host_str
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_str);
    let loopback = is_loopback_url(&url);

    match url.scheme() {
        "https" => {
            if let Ok(ip) = bare_host.parse::<IpAddr>() {
                if !ip.is_loopback() && !is_public_ip(ip) {
                    return Err(TtsError::InvalidRequest(
                        "TTS base_url 拒绝访问非回环内网或保留 IP 地址".into(),
                    ));
                }
            }
            Ok(url)
        }
        "http" if loopback => Ok(url),
        "http" => Err(TtsError::InvalidRequest(
            "TTS 外部端点必须使用 HTTPS（HTTP 仅允许本机回环地址）".into(),
        )),
        _ => Err(TtsError::InvalidRequest(
            "TTS base_url 仅支持 HTTPS 或本机回环 HTTP".into(),
        )),
    }
}

fn build_tts_http_client(base_url: &reqwest::Url) -> Result<reqwest::Client, TtsError> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_REQUEST_TIMEOUT);
    if is_loopback_url(base_url) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|err| TtsError::Unavailable(format!("构造 TTS HTTP 客户端失败：{err}")))
}

fn join_endpoint(base: &reqwest::Url, suffix: &str) -> Result<reqwest::Url, TtsError> {
    let trimmed_suffix = suffix.trim_start_matches('/');
    let base_path = base.path().trim_end_matches('/');
    let target_tail = format!("/{trimmed_suffix}");
    if base_path.ends_with(&target_tail) {
        return Ok(base.clone());
    }
    let mut normalized = base.clone();
    let new_path = if base_path.is_empty() {
        format!("/{trimmed_suffix}")
    } else {
        format!("{base_path}/{trimmed_suffix}")
    };
    normalized.set_path(&new_path);
    normalized.set_query(None);
    Ok(normalized)
}

fn validate_voice_id_segment(raw: &str) -> Result<&str, TtsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(TtsError::InvalidRequest(
            "voiceId 必须为 1..=128 字符".into(),
        ));
    }
    if trimmed.contains("..")
        || trimmed.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '/' | '\\' | '?' | '#' | '%' | '&')
        })
    {
        return Err(TtsError::InvalidRequest(
            "voiceId 包含非法路径或控制字符".into(),
        ));
    }
    Ok(trimmed)
}

async fn read_response_limited(
    mut response: reqwest::Response,
    max_bytes: usize,
    api_key: &str,
) -> Result<Vec<u8>, TtsError> {
    let mut out = Vec::new();
    let redact_key = (!api_key.is_empty()).then_some(api_key);
    while let Some(chunk) = response.chunk().await.map_err(|err| {
        TtsError::Upstream(redact_secrets(
            &format!("读取 TTS 响应流失败：{err}"),
            &[redact_key],
        ))
    })? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(TtsError::Upstream(format!(
                "TTS 响应体超过上限 {max_bytes} 字节"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn map_upstream_failure(
    response: reqwest::Response,
    api_key: &str,
    context: &str,
) -> TtsError {
    let status = response.status();
    let raw_bytes = read_response_limited(response, MAX_ERROR_BODY_BYTES, api_key)
        .await
        .unwrap_or_default();
    let raw_body = String::from_utf8_lossy(&raw_bytes);
    let snippet: String = raw_body.trim().chars().take(300).collect();
    let detail = if snippet.is_empty() {
        format!("{context}失败（HTTP {}）", status.as_u16())
    } else {
        format!("{context}失败（HTTP {}）：{snippet}", status.as_u16())
    };
    let redact_key = (!api_key.is_empty()).then_some(api_key);
    TtsError::Upstream(redact_secrets(&detail, &[redact_key]))
}

// ─────────────────────────── ElevenLabs 音色查询 ───────────────────────────

/// 拉取 ElevenLabs 兼容服务（包括官方、中转与本机回环 TTS 服务）的可用音色列表。
pub async fn list_voices(base_url: &str, api_key: &str) -> Result<Vec<TtsVoiceInfo>, TtsError> {
    let parsed_base = validate_tts_base_url(base_url)?;
    let key = api_key.trim();
    if key.is_empty() && !is_loopback_url(&parsed_base) {
        return Err(TtsError::InvalidRequest("TTS api_key 不能为空".into()));
    }
    let client = build_tts_http_client(&parsed_base)?;
    let url = join_endpoint(&parsed_base, "voices")?;

    let mut req_builder = client.get(url).header("accept", "application/json");
    if !key.is_empty() {
        req_builder = req_builder
            .header("xi-api-key", key)
            .header("authorization", format!("Bearer {key}"));
    }
    let response = req_builder
        .send()
        .await
        .map_err(|err| {
            let redact_key = (!key.is_empty()).then_some(key);
            TtsError::Upstream(redact_secrets(
                &format!("请求音色列表失败：{err}"),
                &[redact_key],
            ))
        })?;

    if !response.status().is_success() {
        return Err(map_upstream_failure(response, key, "查询音色列表").await);
    }

    let body = read_response_limited(response, MAX_VOICES_RESPONSE_BYTES, key).await?;
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|err| TtsError::Upstream(format!("解析音色列表 JSON 失败：{err}")))?;
    Ok(parse_voices_payload(&payload))
}

fn parse_voices_payload(payload: &Value) -> Vec<TtsVoiceInfo> {
    let entries = payload
        .get("voices")
        .and_then(Value::as_array)
        .or_else(|| payload.get("data").and_then(Value::as_array))
        .or_else(|| payload.as_array());
    let Some(entries) = entries else {
        return Vec::new();
    };

    let mut voices = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = entry
            .get("voice_id")
            .or_else(|| entry.get("voiceId"))
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(id) = id else {
            continue;
        };
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let category = entry
            .get("category")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let preview_url = entry
            .get("preview_url")
            .or_else(|| entry.get("previewUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        voices.push(TtsVoiceInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            category,
            preview_url,
        });
    }
    voices
}

// ─────────────────────────── 统一语音合成入口 ───────────────────────────

/// 统一 TTS 配音合成接口：支持 ElevenLabs 兼容通道、OpenAI Speech 与 Windows SAPI 离线语音，
/// 并自动计算音频时长与智能对齐 T1 字幕轨。
pub async fn synthesize(
    req: &TtsSynthesizeRequest,
    ffmpeg_bin: Option<&Path>,
) -> Result<TtsSynthesizeResult, TtsError> {
    validate_synthesize_common(req)?;

    match req.provider {
        TtsProviderKind::ElevenLabsCompat => synthesize_elevenlabs(req, ffmpeg_bin).await,
        TtsProviderKind::OpenAiSpeech => synthesize_openai_speech(req, ffmpeg_bin).await,
        TtsProviderKind::WindowsSapi => synthesize_windows_sapi(req, ffmpeg_bin),
    }
}

fn validate_synthesize_common(req: &TtsSynthesizeRequest) -> Result<(), TtsError> {
    let trimmed = req.text.trim();
    if trimmed.is_empty() {
        return Err(TtsError::InvalidRequest("配音文本不能为空".into()));
    }
    if trimmed.chars().count() > MAX_SCRIPT_CHARS {
        return Err(TtsError::InvalidRequest(format!(
            "配音文本不能超过 {MAX_SCRIPT_CHARS} 字符"
        )));
    }
    if let Some(speed) = req.speed {
        if !speed.is_finite() || !(0.25..=4.0).contains(&speed) {
            return Err(TtsError::InvalidRequest(
                "speed 必须为 0.25..=4.0 的有限数值".into(),
            ));
        }
    }
    if let Some(stability) = req.stability {
        if !stability.is_finite() || !(0.0..=1.0).contains(&stability) {
            return Err(TtsError::InvalidRequest(
                "stability 必须为 0.0..=1.0 的有限数值".into(),
            ));
        }
    }
    if let Some(similarity) = req.similarity_boost {
        if !similarity.is_finite() || !(0.0..=1.0).contains(&similarity) {
            return Err(TtsError::InvalidRequest(
                "similarityBoost 必须为 0.0..=1.0 的有限数值".into(),
            ));
        }
    }
    Ok(())
}

async fn synthesize_elevenlabs(
    req: &TtsSynthesizeRequest,
    ffmpeg_bin: Option<&Path>,
) -> Result<TtsSynthesizeResult, TtsError> {
    let base_raw = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TtsError::InvalidRequest("ElevenLabs 合成需要提供 baseUrl".into()))?;
    let parsed_base = validate_tts_base_url(base_raw)?;
    let api_key = req.api_key.as_deref().map(str::trim).unwrap_or("");
    if api_key.is_empty() && !is_loopback_url(&parsed_base) {
        return Err(TtsError::InvalidRequest("ElevenLabs 合成需要提供 apiKey".into()));
    }

    let resolved_voice_id = if let Some(vid) = req
        .voice_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_voice_id_segment(vid)?.to_owned()
    } else if let Some(vname) = req
        .voice_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let voices = list_voices(base_raw, api_key).await?;
        let matched = voices
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(vname) || v.id.eq_ignore_ascii_case(vname))
            .ok_or_else(|| {
                TtsError::InvalidRequest(format!("未在音色列表中找到匹配 '{vname}' 的音色"))
            })?;
        validate_voice_id_segment(&matched.id)?.to_owned()
    } else {
        return Err(TtsError::InvalidRequest(
            "ElevenLabs 合成需要提供 voiceId 或 voiceName".into(),
        ));
    };

    let explicit_model_id = req
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_official_elevenlabs = parsed_base
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("api.elevenlabs.io"));
    let resolved_model_id = explicit_model_id.or_else(|| {
        if is_official_elevenlabs {
            Some(DEFAULT_ELEVENLABS_MODEL)
        } else {
            None
        }
    });

    let mut voice_settings = serde_json::Map::new();
    voice_settings.insert(
        "stability".to_owned(),
        json!(req.stability.unwrap_or(0.5).clamp(0.0, 1.0)),
    );
    voice_settings.insert(
        "similarity_boost".to_owned(),
        json!(req.similarity_boost.unwrap_or(0.75).clamp(0.0, 1.0)),
    );
    if let Some(speed) = req.speed {
        voice_settings.insert("speed".to_owned(), json!(speed.clamp(0.25, 4.0)));
    }

    let mut payload = serde_json::Map::new();
    payload.insert("text".to_owned(), json!(req.text.trim()));
    if let Some(model_id) = resolved_model_id {
        payload.insert("model_id".to_owned(), json!(model_id));
    }
    payload.insert("voice_settings".to_owned(), Value::Object(voice_settings));
    let body = Value::Object(payload);

    let client = build_tts_http_client(&parsed_base)?;
    let url = join_endpoint(&parsed_base, &format!("text-to-speech/{resolved_voice_id}"))?;
    let mut req_builder = client
        .post(url)
        .header("accept", "audio/mpeg, audio/wav, audio/*");
    if !api_key.is_empty() {
        req_builder = req_builder
            .header("xi-api-key", api_key)
            .header("authorization", format!("Bearer {api_key}"));
    }
    let response = req_builder
        .json(&body)
        .send()
        .await
        .map_err(|err| {
            let redact_key = (!api_key.is_empty()).then_some(api_key);
            TtsError::Upstream(redact_secrets(
                &format!("ElevenLabs 语音合成请求失败：{err}"),
                &[redact_key],
            ))
        })?;

    if !response.status().is_success() {
        return Err(map_upstream_failure(response, api_key, "ElevenLabs 语音合成").await);
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let audio_bytes = read_response_limited(response, MAX_AUDIO_RESPONSE_BYTES, api_key).await?;
    finalize_audio_result(
        audio_bytes,
        content_type.as_deref(),
        &req.text,
        resolved_voice_id,
        ffmpeg_bin,
        api_key,
    )
}

async fn synthesize_openai_speech(
    req: &TtsSynthesizeRequest,
    ffmpeg_bin: Option<&Path>,
) -> Result<TtsSynthesizeResult, TtsError> {
    let base_raw = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| TtsError::InvalidRequest("OpenAI Speech 合成需要提供 baseUrl".into()))?;
    let parsed_base = validate_tts_base_url(base_raw)?;
    let api_key = req.api_key.as_deref().map(str::trim).unwrap_or("");
    if api_key.is_empty() && !is_loopback_url(&parsed_base) {
        return Err(TtsError::InvalidRequest("OpenAI Speech 合成需要提供 apiKey".into()));
    }

    let resolved_voice_id = req
        .voice_id
        .as_deref()
        .or(req.voice_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_OPENAI_VOICE)
        .to_owned();
    let model = req
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_OPENAI_SPEECH_MODEL);

    let mut payload = serde_json::Map::new();
    payload.insert("model".to_owned(), json!(model));
    payload.insert("input".to_owned(), json!(req.text.trim()));
    payload.insert("voice".to_owned(), json!(resolved_voice_id));
    payload.insert("response_format".to_owned(), json!("mp3"));
    if let Some(speed) = req.speed {
        payload.insert("speed".to_owned(), json!(speed.clamp(0.25, 4.0)));
    }

    let client = build_tts_http_client(&parsed_base)?;
    let url = join_endpoint(&parsed_base, "audio/speech")?;
    let mut req_builder = client
        .post(url)
        .header("accept", "audio/mpeg, audio/wav, audio/*");
    if !api_key.is_empty() {
        req_builder = req_builder.header("authorization", format!("Bearer {api_key}"));
    }
    let response = req_builder
        .json(&Value::Object(payload))
        .send()
        .await
        .map_err(|err| {
            let redact_key = (!api_key.is_empty()).then_some(api_key);
            TtsError::Upstream(redact_secrets(
                &format!("OpenAI Speech 语音合成请求失败：{err}"),
                &[redact_key],
            ))
        })?;

    if !response.status().is_success() {
        return Err(map_upstream_failure(response, api_key, "OpenAI Speech 语音合成").await);
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let audio_bytes = read_response_limited(response, MAX_AUDIO_RESPONSE_BYTES, api_key).await?;
    finalize_audio_result(
        audio_bytes,
        content_type.as_deref(),
        &req.text,
        resolved_voice_id,
        ffmpeg_bin,
        api_key,
    )
}

#[cfg(windows)]
fn synthesize_windows_sapi(
    req: &TtsSynthesizeRequest,
    ffmpeg_bin: Option<&Path>,
) -> Result<TtsSynthesizeResult, TtsError> {
    let temp_dir = std::env::temp_dir().join(format!("studio-sapi-tts-{}", Uuid::new_v4()));
    fs::create_dir_all(&temp_dir)?;
    let _guard = TempDirGuard(temp_dir.clone());

    let text_path = temp_dir.join("script.txt");
    let wav_path = temp_dir.join("speech.wav");
    fs::write(&text_path, req.text.trim().as_bytes())?;

    let desired_voice = req
        .voice_name
        .as_deref()
        .or(req.voice_id.as_deref())
        .map(str::trim)
        .unwrap_or_default();
    let sapi_rate: i32 = req
        .speed
        .map(|s| ((s.clamp(0.25, 4.0) - 1.0) * 5.0).round().clamp(-10.0, 10.0) as i32)
        .unwrap_or(0);

    // Static script reading all user inputs strictly from files / environment variables (zero injection).
    let ps_script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$synth = New-Object System.Speech.Synthesis.SpeechSynthesizer
try {
    $wanted = $env:STUDIO_TTS_VOICE
    if (-not [string]::IsNullOrWhiteSpace($wanted)) {
        $installed = $synth.GetInstalledVoices() | Where-Object { $_.Enabled }
        $exact = $installed | Where-Object { $_.VoiceInfo.Name -ieq $wanted } | Select-Object -First 1
        if (-not $exact) {
            $exact = $installed | Where-Object { $_.VoiceInfo.Name -ilike "*$wanted*" } | Select-Object -First 1
        }
        if ($exact) {
            $synth.SelectVoice($exact.VoiceInfo.Name)
        }
    }
    $rateVal = 0
    if ([int]::TryParse($env:STUDIO_TTS_RATE, [ref]$rateVal)) {
        $synth.Rate = [Math]::Max(-10, [Math]::Min(10, $rateVal))
    }
    $text = [System.IO.File]::ReadAllText($env:STUDIO_TTS_TEXT_FILE, [System.Text.Encoding]::UTF8)
    $synth.SetOutputToWaveFile($env:STUDIO_TTS_OUT_WAV)
    $synth.Speak($text)
    [Console]::Out.Write($synth.Voice.Name)
} finally {
    $synth.Dispose()
}
"#;

    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            ps_script,
        ])
        .env("STUDIO_TTS_TEXT_FILE", &text_path)
        .env("STUDIO_TTS_OUT_WAV", &wav_path)
        .env("STUDIO_TTS_VOICE", desired_voice)
        .env("STUDIO_TTS_RATE", sapi_rate.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut command);

    let (status, stdout, stderr) = run_command_with_timeout(command, SAPI_TIMEOUT_MS)
        .map_err(|err| TtsError::Unavailable(format!("Windows SAPI 执行失败：{err}")))?;
    if !status.success() {
        let err_tail = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(TtsError::Unavailable(if err_tail.is_empty() {
            format!("Windows SAPI 退出码 {:?}", status.code())
        } else {
            format!("Windows SAPI 合成失败：{err_tail}")
        }));
    }

    let audio_bytes = fs::read(&wav_path)?;
    if audio_bytes.len() < 44 {
        return Err(TtsError::Unavailable("Windows SAPI 未生成有效 WAV 音频".into()));
    }
    let resolved_voice = {
        let out = String::from_utf8_lossy(&stdout).trim().to_owned();
        if out.is_empty() {
            if desired_voice.is_empty() {
                "windows-sapi-default".to_owned()
            } else {
                desired_voice.to_owned()
            }
        } else {
            out
        }
    };
    let duration_ms = resolve_audio_duration_ms(&audio_bytes, "wav", &req.text, ffmpeg_bin);
    let aligned_overlays = auto_align_subtitles(&req.text, 0, duration_ms);

    Ok(TtsSynthesizeResult {
        audio_bytes,
        extension: "wav".to_owned(),
        mime_type: "audio/wav".to_owned(),
        duration_ms,
        resolved_voice_id: resolved_voice,
        aligned_overlays,
    })
}

#[cfg(not(windows))]
fn synthesize_windows_sapi(
    _req: &TtsSynthesizeRequest,
    _ffmpeg_bin: Option<&Path>,
) -> Result<TtsSynthesizeResult, TtsError> {
    Err(TtsError::Unavailable(
        "Windows SAPI 仅在 Windows 平台可用".into(),
    ))
}

fn finalize_audio_result(
    audio_bytes: Vec<u8>,
    content_type: Option<&str>,
    script: &str,
    resolved_voice_id: String,
    ffmpeg_bin: Option<&Path>,
    api_key: &str,
) -> Result<TtsSynthesizeResult, TtsError> {
    if audio_bytes.is_empty() {
        return Err(TtsError::Upstream("TTS 上游返回了空音频体".into()));
    }
    if content_type
        .map(|ct| ct.to_ascii_lowercase().contains("application/json"))
        .unwrap_or(false)
        && audio_bytes.first() == Some(&b'{')
    {
        let snippet: String = String::from_utf8_lossy(&audio_bytes)
            .trim()
            .chars()
            .take(300)
            .collect();
        let redact_key = (!api_key.is_empty()).then_some(api_key);
        return Err(TtsError::Upstream(redact_secrets(
            &format!("TTS 上游返回了 JSON 而非音频：{snippet}"),
            &[redact_key],
        )));
    }

    let (extension, mime_type) = detect_audio_format(&audio_bytes, content_type);
    let duration_ms = resolve_audio_duration_ms(&audio_bytes, extension, script, ffmpeg_bin);
    let aligned_overlays = auto_align_subtitles(script, 0, duration_ms);

    Ok(TtsSynthesizeResult {
        audio_bytes,
        extension: extension.to_owned(),
        mime_type: mime_type.to_owned(),
        duration_ms,
        resolved_voice_id,
        aligned_overlays,
    })
}

fn detect_audio_format(bytes: &[u8], content_type: Option<&str>) -> (&'static str, &'static str) {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return ("wav", "audio/wav");
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"OggS" {
        return ("ogg", "audio/ogg");
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"fLaC" {
        return ("flac", "audio/flac");
    }
    if bytes.len() >= 3 && &bytes[0..3] == b"ID3" {
        return ("mp3", "audio/mpeg");
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0 {
        return ("mp3", "audio/mpeg");
    }
    if let Some(ct) = content_type {
        let lower = ct.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        match lower.as_str() {
            "audio/wav" | "audio/wave" | "audio/x-wav" => return ("wav", "audio/wav"),
            "audio/ogg" => return ("ogg", "audio/ogg"),
            "audio/flac" => return ("flac", "audio/flac"),
            "audio/aac" => return ("aac", "audio/aac"),
            "audio/mp4" | "audio/m4a" => return ("m4a", "audio/mp4"),
            "audio/mpeg" | "audio/mp3" => return ("mp3", "audio/mpeg"),
            _ => {}
        }
    }
    ("mp3", "audio/mpeg")
}

// ─────────────────────────── 精准音频时长测算 ───────────────────────────

fn resolve_audio_duration_ms(
    audio_bytes: &[u8],
    extension: &str,
    script: &str,
    ffmpeg_bin: Option<&Path>,
) -> u64 {
    if extension == "wav" {
        if let Some(ms) = parse_wav_duration_ms(audio_bytes) {
            return ms.max(100);
        }
    }
    if let Some(ffprobe) = ffmpeg_bin.map(derive_ffprobe_path) {
        if let Some(ms) = probe_audio_bytes_duration_ms(&ffprobe, audio_bytes, extension) {
            return ms.max(100);
        }
    }
    if extension == "mp3" {
        if let Some(ms) = parse_mp3_duration_ms(audio_bytes) {
            return ms.max(100);
        }
    }
    estimate_duration_ms_from_script(script)
}

/// 纯 Rust 解析 RIFF/WAVE 头中的 `fmt ` 与 `data` chunk，精确计算毫秒时长。
pub(crate) fn parse_wav_duration_ms(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_size: Option<u64> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let available = bytes.len().saturating_sub(payload_start);
        let effective_len = chunk_len.min(available);

        if chunk_id == b"fmt " && effective_len >= 16 {
            let br = u32::from_le_bytes([
                bytes[payload_start + 8],
                bytes[payload_start + 9],
                bytes[payload_start + 10],
                bytes[payload_start + 11],
            ]);
            if br > 0 {
                byte_rate = Some(br);
            }
        } else if chunk_id == b"data" {
            // Streaming WAV generators may write 0xFFFFFFFF in header; trust actual remaining length then.
            let real_len = if chunk_len == 0xFFFF_FFFF {
                available as u64
            } else {
                effective_len as u64
            };
            data_size = Some(real_len);
        }

        let padded = chunk_len.saturating_add(chunk_len & 1);
        pos = payload_start.saturating_add(padded);
        if pos <= payload_start && padded > 0 {
            break;
        }
    }

    let (br, ds) = (byte_rate?, data_size?);
    if br == 0 || ds == 0 {
        return None;
    }
    let ms = ((ds as f64) * 1000.0 / (br as f64)).round();
    if ms.is_finite() && ms >= 1.0 {
        Some(ms as u64)
    } else {
        None
    }
}

/// 纯 Rust 遍历 MPEG Audio 帧头累计时长（支持 CBR/VBR MP3，零外部依赖）。
pub(crate) fn parse_mp3_duration_ms(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 4 {
        return None;
    }
    let mut pos = 0usize;
    // Skip optional ID3v2 header
    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        let size = (((bytes[6] & 0x7F) as usize) << 21)
            | (((bytes[7] & 0x7F) as usize) << 14)
            | (((bytes[8] & 0x7F) as usize) << 7)
            | ((bytes[9] & 0x7F) as usize);
        pos = 10usize.saturating_add(size);
        if (bytes[5] & 0x10) != 0 {
            pos = pos.saturating_add(10); // ID3v2 footer
        }
    }

    const BITRATES_V1_L3: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const BITRATES_V2_L3: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const SAMPLE_RATES_V1: [u32; 4] = [44_100, 48_000, 32_000, 0];
    const SAMPLE_RATES_V2: [u32; 4] = [22_050, 24_000, 16_000, 0];
    const SAMPLE_RATES_V25: [u32; 4] = [11_025, 12_000, 8_000, 0];

    let mut total_sec = 0.0_f64;
    let mut frames = 0u64;

    while pos + 4 <= bytes.len() {
        let b0 = bytes[pos];
        let b1 = bytes[pos + 1];
        if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
            pos += 1;
            continue;
        }
        let version_bits = (b1 >> 3) & 0x03;
        let layer_bits = (b1 >> 1) & 0x03;
        let b2 = bytes[pos + 2];
        let bitrate_idx = ((b2 >> 4) & 0x0F) as usize;
        let sr_idx = ((b2 >> 2) & 0x03) as usize;
        let padding = ((b2 >> 1) & 0x01) as usize;

        if version_bits == 1 || layer_bits != 1 {
            pos += 1;
            continue;
        }
        let is_v1 = version_bits == 3;
        let bitrate_kbps = if is_v1 {
            BITRATES_V1_L3[bitrate_idx]
        } else {
            BITRATES_V2_L3[bitrate_idx]
        };
        let sample_rate = match version_bits {
            3 => SAMPLE_RATES_V1[sr_idx],
            2 => SAMPLE_RATES_V2[sr_idx],
            0 => SAMPLE_RATES_V25[sr_idx],
            _ => 0,
        };
        if bitrate_kbps == 0 || sample_rate == 0 {
            pos += 1;
            continue;
        }
        let samples_per_frame: u32 = if is_v1 { 1152 } else { 576 };
        let frame_len =
            (((samples_per_frame as usize / 8) * (bitrate_kbps as usize * 1000))
                / sample_rate as usize)
                + padding;
        if frame_len < 4 || pos + frame_len > bytes.len() {
            break;
        }
        total_sec += (samples_per_frame as f64) / (sample_rate as f64);
        frames += 1;
        pos += frame_len;
    }

    if frames > 0 && total_sec > 0.0 {
        Some((total_sec * 1000.0).round().max(1.0) as u64)
    } else {
        None
    }
}

fn estimate_duration_ms_from_script(script: &str) -> u64 {
    let units: f64 = script.chars().map(char_timing_weight).sum();
    ((units * 220.0).round() as u64).max(500)
}

fn derive_ffprobe_path(ffmpeg_bin: &Path) -> PathBuf {
    let stem = ffmpeg_bin
        .file_stem()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    if stem.eq_ignore_ascii_case("ffmpeg") {
        let mut name = OsString::from("ffprobe");
        if let Some(ext) = ffmpeg_bin.extension() {
            name.push(".");
            name.push(ext);
        }
        return ffmpeg_bin.with_file_name(name);
    }
    ffmpeg_bin.to_path_buf()
}

fn probe_audio_bytes_duration_ms(
    ffprobe_path: &Path,
    audio_bytes: &[u8],
    extension: &str,
) -> Option<u64> {
    let temp_dir = std::env::temp_dir().join(format!("studio-tts-probe-{}", Uuid::new_v4()));
    fs::create_dir_all(&temp_dir).ok()?;
    let _guard = TempDirGuard(temp_dir.clone());
    let file_path = temp_dir.join(format!("audio.{extension}"));
    fs::write(&file_path, audio_bytes).ok()?;

    let mut command = Command::new(ffprobe_path);
    command
        .args([
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file,crypto,data"),
            OsString::from("-show_entries"),
            OsString::from("format=duration"),
            OsString::from("-of"),
            OsString::from("json"),
            OsString::from("-i"),
            file_path.as_os_str().to_owned(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut command);

    let (status, stdout, _) = run_command_with_timeout(command, FFPROBE_TIMEOUT_MS).ok()?;
    if !status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&stdout).ok()?;
    let seconds = val
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| {
            d.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| d.as_f64())
        })
        .filter(|s| s.is_finite() && *s > 0.0)?;
    Some((seconds * 1000.0).round().max(1.0) as u64)
}

fn read_limited_stream<R: Read>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let rem = limit.saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(rem)]);
            }
        }
    }
    out
}

fn run_command_with_timeout(
    mut command: Command,
    timeout_ms: u64,
) -> std::io::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_handle = thread::spawn(move || {
        stdout
            .map(|s| read_limited_stream(s, 64 * 1024))
            .unwrap_or_default()
    });
    let err_handle = thread::spawn(move || {
        stderr
            .map(|s| read_limited_stream(s, 64 * 1024))
            .unwrap_or_default()
    });
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(30)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                let _ = err_handle.join();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "sub-command timed out",
                ));
            }
        }
    };
    let out = out_handle.join().unwrap_or_default();
    let err = err_handle.join().unwrap_or_default();
    Ok((status, out, err))
}

// ─────────────────────────── 智能字幕自动打轴引擎 ───────────────────────────

fn is_strong_sentence_end(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '；' | '…' | '.' | '!' | '?' | ';')
}

fn is_closing_quote_or_trail(c: char) -> bool {
    matches!(
        c,
        '”' | '’' | '」' | '』' | '》' | '）' | ')' | '"' | '\'' | '。' | '！' | '？' | '…' | '.'
            | '!' | '?'
    )
}

fn is_weak_clause_break(c: char) -> bool {
    matches!(c, '，' | '、' | '：' | ',' | ':' | '—' | '–')
}

fn is_pure_punctuation(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_whitespace()
            || is_strong_sentence_end(c)
            || is_weak_clause_break(c)
            || is_closing_quote_or_trail(c)
    })
}

fn char_timing_weight(c: char) -> f64 {
    if c.is_whitespace() {
        0.0
    } else if is_strong_sentence_end(c) || is_weak_clause_break(c) || is_closing_quote_or_trail(c) {
        0.25
    } else if c.is_ascii() {
        0.5
    } else {
        1.0
    }
}

fn split_line_into_strong_sentences(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        current.push(ch);

        let is_decimal_dot = ch == '.'
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit();

        if is_strong_sentence_end(ch) && !is_decimal_dot {
            while i + 1 < chars.len() && is_closing_quote_or_trail(chars[i + 1]) {
                i += 1;
                current.push(chars[i]);
            }
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                if is_pure_punctuation(trimmed) {
                    if let Some(prev) = segments.last_mut() {
                        prev.push_str(trimmed);
                    }
                } else {
                    segments.push(trimmed.to_owned());
                }
            }
            current.clear();
        }
        i += 1;
    }

    let tail = current.trim();
    if !tail.is_empty() {
        if is_pure_punctuation(tail) {
            if let Some(prev) = segments.last_mut() {
                prev.push_str(tail);
            } else {
                segments.push(tail.to_owned());
            }
        } else {
            segments.push(tail.to_owned());
        }
    }

    segments
}

fn hard_wrap_clause(clause: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut remaining = clause.trim();
    while remaining.chars().count() > max_chars {
        let chars: Vec<(usize, char)> = remaining.char_indices().collect();
        // Prefer breaking at the last whitespace within [max_chars/2 .. max_chars] to avoid splitting English words.
        let mut split_char_idx = max_chars;
        for idx in (max_chars / 2..=max_chars).rev() {
            if idx < chars.len() && chars[idx].1.is_whitespace() {
                split_char_idx = idx;
                break;
            }
        }
        let byte_idx = chars[split_char_idx].0;
        let head = remaining[..byte_idx].trim();
        if !head.is_empty() {
            out.push(head.to_owned());
        }
        remaining = remaining[byte_idx..].trim();
    }
    if !remaining.is_empty() {
        out.push(remaining.to_owned());
    }
    out
}

fn split_long_sentence(sentence: &str, max_chars: usize) -> Vec<String> {
    if sentence.chars().count() <= max_chars {
        return vec![sentence.to_owned()];
    }

    // First split along weak punctuation (commas, colons, enumeration commas), keeping punctuation attached.
    let mut clauses: Vec<String> = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = sentence.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        current.push(ch);
        if is_weak_clause_break(ch) {
            while i + 1 < chars.len() && is_closing_quote_or_trail(chars[i + 1]) {
                i += 1;
                current.push(chars[i]);
            }
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                clauses.push(trimmed.to_owned());
            }
            current.clear();
        }
        i += 1;
    }
    let tail = current.trim();
    if !tail.is_empty() {
        clauses.push(tail.to_owned());
    }

    // Greedily merge short adjacent clauses while respecting `max_chars`, hard-wrapping any single long clause.
    let mut result: Vec<String> = Vec::new();
    let mut acc = String::new();
    for clause in clauses {
        if clause.chars().count() > max_chars {
            if !acc.is_empty() {
                result.push(std::mem::take(&mut acc));
            }
            result.extend(hard_wrap_clause(&clause, max_chars));
            continue;
        }
        if acc.is_empty() {
            acc = clause;
        } else {
            let needs_space = acc
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | ':'))
                && clause.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
            let joined_len =
                acc.chars().count() + usize::from(needs_space) + clause.chars().count();
            if joined_len <= max_chars {
                if needs_space {
                    acc.push(' ');
                }
                acc.push_str(&clause);
            } else {
                result.push(std::mem::replace(&mut acc, clause));
            }
        }
    }
    if !acc.is_empty() {
        result.push(acc);
    }
    result
}

/// 按中文/英文句号、问号、感叹号、换行、长逗号智能切分自然字幕句（每句 ≤ 26 字视觉美观），
/// 按各句有效字符权重线性分配起止毫秒，输出可直接一键写入视频 T1 花字轨的 `Vec<VideoTextOverlay>`。
pub fn auto_align_subtitles(
    script: &str,
    start_ms: u64,
    total_duration_ms: u64,
) -> Vec<VideoTextOverlay> {
    if total_duration_ms == 0 || script.trim().is_empty() {
        return Vec::new();
    }

    let normalized = script.replace("\r\n", "\n").replace('\r', "\n");
    let mut chunks: Vec<String> = Vec::new();
    for raw_line in normalized.lines() {
        let clean_line: String = raw_line
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>();
        let trimmed = clean_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        for sentence in split_line_into_strong_sentences(trimmed) {
            chunks.extend(split_long_sentence(&sentence, SUBTITLE_MAX_CHARS));
        }
    }

    if chunks.is_empty() {
        return Vec::new();
    }

    // If duration in ms is smaller than chunk count, merge tail chunks so every cue has end_ms > start_ms.
    let max_cues = (total_duration_ms as usize).max(1);
    if chunks.len() > max_cues {
        let tail = chunks.split_off(max_cues - 1).join(" ");
        chunks.push(tail.chars().take(500).collect());
    }

    let weights: Vec<f64> = chunks
        .iter()
        .map(|chunk| chunk.chars().map(char_timing_weight).sum::<f64>().max(1.0))
        .collect();
    let total_weight: f64 = weights.iter().sum::<f64>().max(1.0);
    let end_limit = start_ms.saturating_add(total_duration_ms);
    let count = chunks.len();

    let mut overlays = Vec::with_capacity(count);
    let mut cursor_ms = start_ms;
    let mut acc_weight = 0.0_f64;

    for (idx, (text, weight)) in chunks.into_iter().zip(weights.into_iter()).enumerate() {
        acc_weight += weight;
        let seg_start = cursor_ms;
        let seg_end = if idx + 1 == count {
            end_limit
        } else {
            let remaining_after = (count - 1 - idx) as u64;
            let raw_end = start_ms.saturating_add(
                ((total_duration_ms as f64) * (acc_weight / total_weight)).round() as u64,
            );
            let min_end = seg_start.saturating_add(1);
            let max_end = end_limit.saturating_sub(remaining_after).max(min_end);
            raw_end.clamp(min_end, max_end)
        };
        cursor_ms = seg_end;

        overlays.push(VideoTextOverlay {
            id: Uuid::new_v4().to_string(),
            text,
            start_ms: seg_start,
            end_ms: seg_end,
            x_ratio: 0.5,
            y_ratio: 0.84,
            font_size: 44,
            color: "#F4F2FF".to_owned(),
            bg_color: None,
            style: "subtitle".to_owned(),
        });
    }

    overlays
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[derive(Clone, Debug)]
    struct RecordedReq {
        method: String,
        path: String,
        headers: String,
        body: Vec<u8>,
    }

    struct MockReply {
        status: u16,
        content_type: &'static str,
        body: Vec<u8>,
    }

    async fn read_mock_http_request(stream: &mut TcpStream) -> RecordedReq {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0, "connection closed before headers finished");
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
        RecordedReq {
            method,
            path,
            headers: head_str.to_ascii_lowercase(),
            body: raw[header_end..header_end + content_length].to_vec(),
        }
    }

    async fn spawn_tts_mock<F>(
        expected: usize,
        handler: F,
    ) -> (String, Arc<Mutex<Vec<RecordedReq>>>, tokio::task::JoinHandle<()>)
    where
        F: Fn(usize, &RecordedReq) -> MockReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);

        let handle = tokio::spawn(async move {
            for idx in 0..expected {
                let (mut socket, _) = listener.accept().await.unwrap();
                let req = read_mock_http_request(&mut socket).await;
                let reply = handler(idx, &req);
                rec_clone.lock().unwrap().push(req);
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

        (format!("http://{addr}/v1"), recorded, handle)
    }

    fn build_pcm_wav_bytes(sample_rate: u32, channels: u16, duration_ms: u64) -> Vec<u8> {
        let bits_per_sample: u16 = 16;
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
        let block_align = channels * (bits_per_sample / 8);
        let data_bytes = ((byte_rate as u64 * duration_ms) / 1000) as usize;
        let aligned_data = data_bytes - (data_bytes % (block_align as usize));
        let riff_size = (36 + aligned_data) as u32;

        let mut out = Vec::with_capacity(44 + aligned_data);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(aligned_data as u32).to_le_bytes());
        out.resize(44 + aligned_data, 0u8);
        out
    }

    fn build_synthetic_mp3_bytes(frame_count: usize) -> Vec<u8> {
        // MPEG-1 Layer III, 128 kbps, 44.1 kHz, no padding -> frame_len = 417 bytes, ~26.122ms/frame
        let frame_len = 417usize;
        let mut out = Vec::with_capacity(frame_count * frame_len);
        for _ in 0..frame_count {
            let mut frame = vec![0u8; frame_len];
            frame[0] = 0xFF;
            frame[1] = 0xFB; // MPEG1 Layer3 no CRC
            frame[2] = 0x90; // 128kbps, 44100Hz, padding=0
            frame[3] = 0x00;
            out.extend_from_slice(&frame);
        }
        out
    }

    #[test]
    fn auto_align_subtitles_splits_sentences_respects_26_char_cap_and_exact_total_duration() {
        assert!(auto_align_subtitles("   ", 0, 5000).is_empty());
        assert!(auto_align_subtitles("你好世界", 0, 0).is_empty());

        let script = "欢迎来到创意画室！今天我们一起体验画中画关键帧动画，以及版本 2.5 的智能字幕自动打轴功能。\n这是一个没有任何标点符号的超长中文测试句子用来验证超过二十六个字符时能够自动切分均匀美观。";
        let overlays = auto_align_subtitles(script, 1000, 12_000);
        assert!(
            overlays.len() >= 4,
            "expected natural multi-sentence split, got {}",
            overlays.len()
        );
        assert_eq!(overlays.first().unwrap().start_ms, 1000);
        assert_eq!(overlays.last().unwrap().end_ms, 13_000);

        let mut total = 0u64;
        for (idx, ov) in overlays.iter().enumerate() {
            assert!(ov.start_ms < ov.end_ms, "cue {idx} must have positive length");
            assert!(
                ov.text.chars().count() <= SUBTITLE_MAX_CHARS,
                "cue {idx} exceeded 26 chars: {} ({})",
                ov.text,
                ov.text.chars().count()
            );
            if idx + 1 < overlays.len() {
                assert_eq!(ov.end_ms, overlays[idx + 1].start_ms);
            }
            total += ov.end_ms - ov.start_ms;
        }
        assert_eq!(total, 12_000);

        // Decimal version number "2.5" must never be split across cues
        assert!(
            overlays.iter().any(|ov| ov.text.contains("2.5")),
            "decimal number 2.5 should remain intact: {overlays:?}"
        );
    }

    #[tokio::test]
    async fn elevenlabs_compat_mock_resolves_voice_name_sends_dual_auth_headers_and_aligns_subtitles()
    {
        let mock_key = "test-mock-tts-secret-998877";
        let wav_audio = build_pcm_wav_bytes(24_000, 1, 2500);
        let wav_for_closure = wav_audio.clone();

        let (base_url, recorded, handle) = spawn_tts_mock(2, move |idx, req| match idx {
            0 => {
                assert_eq!(req.method, "GET");
                assert_eq!(req.path, "/v1/voices");
                MockReply {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::to_vec(&json!({
                        "voices": [
                            { "voice_id": "voice-alpha-01", "name": "Moonlight Narrator", "category": "cloned", "preview_url": "https://example.invalid/p.mp3" },
                            { "voice_id": "voice-beta-02", "name": "Studio Announcer", "category": "premade" }
                        ]
                    }))
                    .unwrap(),
                }
            }
            _ => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.path, "/v1/text-to-speech/voice-alpha-01");
                MockReply {
                    status: 200,
                    content_type: "audio/wav",
                    body: wav_for_closure.clone(),
                }
            }
        })
        .await;

        let req = TtsSynthesizeRequest {
            provider: TtsProviderKind::ElevenLabsCompat,
            text: "第一句月光旁白。第二句画中画演示！".into(),
            base_url: Some(base_url),
            api_key: Some(mock_key.into()),
            voice_id: None,
            voice_name: Some("moonlight narrator".into()), // case-insensitive lookup
            model_id: None,
            speed: Some(1.05),
            stability: Some(0.6),
            similarity_boost: Some(0.8),
        };

        let result = synthesize(&req, None).await.unwrap();
        handle.await.unwrap();

        assert_eq!(result.resolved_voice_id, "voice-alpha-01");
        assert_eq!(result.extension, "wav");
        assert_eq!(result.mime_type, "audio/wav");
        assert_eq!(result.audio_bytes, wav_audio);
        assert_eq!(result.duration_ms, 2500);
        assert_eq!(result.aligned_overlays.len(), 2);
        assert_eq!(result.aligned_overlays[0].start_ms, 0);
        assert_eq!(result.aligned_overlays[1].end_ms, 2500);

        let logs = recorded.lock().unwrap();
        assert_eq!(logs.len(), 2);
        for item in logs.iter() {
            assert!(
                item.headers.contains(&format!("xi-api-key: {mock_key}")),
                "missing xi-api-key header: {}",
                item.headers
            );
            assert!(
                item.headers
                    .contains(&format!("authorization: bearer {mock_key}")),
                "missing Authorization Bearer header: {}",
                item.headers
            );
        }

        let post_json: Value = serde_json::from_slice(&logs[1].body).unwrap();
        // 第三方兼容端点在未指定 model_id 时应省略该字段，避免上游因不支持 eleven_multilingual_v2 返回 400
        assert!(
            post_json.get("model_id").is_none(),
            "compatible endpoint should omit model_id when unset: {post_json}"
        );
        assert_eq!(post_json["text"], "第一句月光旁白。第二句画中画演示！");
        assert!((post_json["voice_settings"]["stability"].as_f64().unwrap() - 0.6).abs() < 1e-4);
        assert!(
            (post_json["voice_settings"]["similarity_boost"]
                .as_f64()
                .unwrap()
                - 0.8)
                .abs()
                < 1e-4
        );
    }

    #[tokio::test]
    async fn elevenlabs_upstream_error_redacts_api_key_and_never_exposes_secret() {
        let mock_key = concat!("sk-", "synthetic-tts-key-1234567890");
        let echo_key = mock_key.to_owned();
        let (base_url, _recorded, handle) = spawn_tts_mock(1, move |_idx, _req| MockReply {
            status: 401,
            content_type: "application/json",
            body: format!(r#"{{"error":"invalid api key {echo_key} in Bearer {echo_key}"}}"#)
                .into_bytes(),
        })
        .await;

        let req = TtsSynthesizeRequest {
            provider: TtsProviderKind::ElevenLabsCompat,
            text: "测试错误脱敏".into(),
            base_url: Some(base_url),
            api_key: Some(mock_key.into()),
            voice_id: Some("voice-1".into()),
            voice_name: None,
            model_id: None,
            speed: None,
            stability: None,
            similarity_boost: None,
        };

        // Debug representation must never leak api_key
        let debug_str = format!("{req:?}");
        assert!(!debug_str.contains(mock_key));
        assert!(debug_str.contains("[REDACTED]"));

        let err = synthesize(&req, None).await.unwrap_err();
        handle.await.unwrap();
        let err_msg = err.to_string();
        assert!(
            matches!(err, TtsError::Upstream(_)),
            "expected Upstream error, got {err:?}"
        );
        assert!(
            !err_msg.contains(mock_key),
            "error message leaked secret: {err_msg}"
        );
        assert!(err_msg.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn tts_base_url_rejects_non_https_external_and_allows_loopback_and_https() {
        // Non-HTTPS external hosts must be rejected before any network attempt
        for bad in [
            "http://api.example.com/v1",
            "http://192.168.1.10:8000/v1",
            "http://169.254.169.254/latest",
            "https://169.254.169.254/latest",
            "https://user:pass@api.example.com/v1",
            "ftp://api.example.com/v1",
            "https://api.example.com/v1#frag",
        ] {
            let err = list_voices(bad, "synthetic-key-abc12345").await.unwrap_err();
            assert!(
                matches!(err, TtsError::InvalidRequest(_)),
                "expected InvalidRequest for {bad}, got {err:?}"
            );
        }

        // Valid HTTPS external and HTTP loopback pass URL validation
        assert!(validate_tts_base_url("https://api.example.com/v1").is_ok());
        assert!(validate_tts_base_url("http://127.0.0.1:47321/v1").is_ok());
        assert!(validate_tts_base_url("http://localhost:8080/v1").is_ok());
        assert!(validate_tts_base_url("http://[::1]:8080/v1").is_ok());
    }

    #[tokio::test]
    async fn openai_speech_mock_synthesizes_mp3_with_bearer_and_accurate_duration() {
        let mock_key = "test-openai-speech-key-001122";
        let mp3 = build_synthetic_mp3_bytes(80); // 80 * 1152 / 44100 ≈ 2090ms
        let mp3_reply = mp3.clone();

        let (base_url, recorded, handle) = spawn_tts_mock(1, move |_idx, req| {
            assert_eq!(req.method, "POST");
            assert_eq!(req.path, "/v1/audio/speech");
            MockReply {
                status: 200,
                content_type: "audio/mpeg",
                body: mp3_reply.clone(),
            }
        })
        .await;

        let req = TtsSynthesizeRequest {
            provider: TtsProviderKind::OpenAiSpeech,
            text: "Hello studio. Welcome to native audio!".into(),
            base_url: Some(base_url),
            api_key: Some(mock_key.into()),
            voice_id: None,
            voice_name: Some("nova".into()),
            model_id: Some("tts-1-hd".into()),
            speed: Some(1.1),
            stability: None,
            similarity_boost: None,
        };

        let result = synthesize(&req, None).await.unwrap();
        handle.await.unwrap();

        assert_eq!(result.resolved_voice_id, "nova");
        assert_eq!(result.extension, "mp3");
        assert_eq!(result.mime_type, "audio/mpeg");
        assert_eq!(result.audio_bytes, mp3);
        assert!((2050..=2130).contains(&result.duration_ms));
        assert_eq!(result.aligned_overlays.len(), 2);
        assert_eq!(result.aligned_overlays[1].end_ms, result.duration_ms);

        let logs = recorded.lock().unwrap();
        assert!(logs[0]
            .headers
            .contains(&format!("authorization: bearer {mock_key}")));
        let body: Value = serde_json::from_slice(&logs[0].body).unwrap();
        assert_eq!(body["model"], "tts-1-hd");
        assert_eq!(body["voice"], "nova");
        assert_eq!(body["response_format"], "mp3");
    }

    #[test]
    fn tts_types_serialize_to_expected_camel_case_and_snake_case_json() {
        let voice = TtsVoiceInfo {
            id: "v-1".into(),
            name: "Clear Voice".into(),
            category: Some("cloned".into()),
            preview_url: Some("https://example.invalid/preview.mp3".into()),
        };
        let vj = serde_json::to_value(&voice).unwrap();
        assert_eq!(vj["previewUrl"], "https://example.invalid/preview.mp3");

        let req = TtsSynthesizeRequest {
            provider: TtsProviderKind::ElevenLabsCompat,
            text: "测试".into(),
            base_url: Some("https://api.example.com/v1".into()),
            api_key: None,
            voice_id: Some("v-1".into()),
            voice_name: None,
            model_id: Some("eleven_multilingual_v2".into()),
            speed: Some(1.0),
            stability: Some(0.5),
            similarity_boost: Some(0.75),
        };
        let rj = serde_json::to_value(&req).unwrap();
        assert_eq!(rj["provider"], "eleven_labs_compat");
        assert_eq!(rj["baseUrl"], "https://api.example.com/v1");
        assert_eq!(rj["voiceId"], "v-1");
        assert_eq!(rj["similarityBoost"], 0.75);
        assert_eq!(
            serde_json::to_value(TtsProviderKind::OpenAiSpeech).unwrap(),
            "open_ai_speech"
        );
        assert_eq!(
            serde_json::to_value(TtsProviderKind::WindowsSapi).unwrap(),
            "windows_sapi"
        );
    }

    #[tokio::test]
    async fn loopback_tts_allows_empty_api_key_and_omits_auth_headers_while_external_still_requires_key() {
        let mp3 = build_synthetic_mp3_bytes(40);
        let mp3_for_speech = mp3.clone();
        let wav = build_pcm_wav_bytes(24_000, 1, 1000);
        let wav_for_el = wav.clone();

        let (base_url, recorded, handle) = spawn_tts_mock(3, move |idx, req| match idx {
            0 => {
                assert_eq!(req.method, "GET");
                assert_eq!(req.path, "/v1/voices");
                MockReply {
                    status: 200,
                    content_type: "application/json",
                    body: serde_json::to_vec(&json!({
                        "voices": [
                            { "voice_id": "example_voice_01", "name": "示例回环音色" }
                        ]
                    }))
                    .unwrap(),
                }
            }
            1 => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.path, "/v1/audio/speech");
                MockReply {
                    status: 200,
                    content_type: "audio/mpeg",
                    body: mp3_for_speech.clone(),
                }
            }
            _ => {
                assert_eq!(req.method, "POST");
                assert_eq!(req.path, "/v1/text-to-speech/example_voice_01");
                MockReply {
                    status: 200,
                    content_type: "audio/wav",
                    body: wav_for_el.clone(),
                }
            }
        })
        .await;

        // 1. 回环 list_voices 允许空 apiKey
        let voices = list_voices(&base_url, "").await.unwrap();
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].id, "example_voice_01");

        // 2. 回环 OpenAI Speech 允许 None/空 apiKey（直连本机回环原声）
        let speech_req = TtsSynthesizeRequest {
            provider: TtsProviderKind::OpenAiSpeech,
            text: "你好，这是回环语音测试。".into(),
            base_url: Some(base_url.clone()),
            api_key: None,
            voice_id: Some("zh".into()),
            voice_name: None,
            model_id: Some("tts-1".into()),
            speed: Some(1.0),
            stability: None,
            similarity_boost: None,
        };
        let speech_res = synthesize(&speech_req, None).await.unwrap();
        assert_eq!(speech_res.extension, "mp3");
        assert_eq!(speech_res.audio_bytes, mp3);

        // 3. 回环 ElevenLabs 兼容通道同样允许空 apiKey
        let el_req = TtsSynthesizeRequest {
            provider: TtsProviderKind::ElevenLabsCompat,
            text: "回环本地测试".into(),
            base_url: Some(base_url),
            api_key: Some("   ".into()),
            voice_id: Some("example_voice_01".into()),
            voice_name: None,
            model_id: None,
            speed: None,
            stability: None,
            similarity_boost: None,
        };
        let el_res = synthesize(&el_req, None).await.unwrap();
        assert_eq!(el_res.extension, "wav");
        assert_eq!(el_res.audio_bytes, wav);
        handle.await.unwrap();

        // 校验全部 3 次回环请求在空 key 时都未发送认证请求头
        let xi_hdr = ["xi", "api", "key:"].join("-");
        let logs = recorded.lock().unwrap();
        assert_eq!(logs.len(), 3);
        for (idx, item) in logs.iter().enumerate() {
            assert!(
                !item.headers.contains("authorization:"),
                "request {idx} should omit Authorization header when apiKey is empty: {}",
                item.headers
            );
            assert!(
                !item.headers.contains(&xi_hdr),
                "request {idx} should omit ElevenLabs key header when apiKey is empty: {}",
                item.headers
            );
        }

        // 4. 外部 HTTPS 地址仍严格拒绝空 apiKey
        assert!(matches!(
            list_voices("https://api.example.com/v1", "").await,
            Err(TtsError::InvalidRequest(_))
        ));
        let ext_speech = TtsSynthesizeRequest {
            base_url: Some("https://api.example.com/v1".into()),
            api_key: None,
            ..speech_req
        };
        assert!(matches!(
            synthesize(&ext_speech, None).await,
            Err(TtsError::InvalidRequest(_))
        ));
        let ext_el = TtsSynthesizeRequest {
            base_url: Some("https://api.example.com/v1".into()),
            api_key: None,
            ..el_req
        };
        assert!(matches!(
            synthesize(&ext_el, None).await,
            Err(TtsError::InvalidRequest(_))
        ));
    }

    #[test]
    fn wav_and_mp3_duration_parsers_compute_exact_milliseconds() {
        let wav = build_pcm_wav_bytes(48_000, 2, 3250);
        assert_eq!(parse_wav_duration_ms(&wav), Some(3250));

        let mp3 = build_synthetic_mp3_bytes(100); // 100 * 1152 / 44100 ≈ 2612ms
        let ms = parse_mp3_duration_ms(&mp3).unwrap();
        assert!((2600..=2625).contains(&ms), "unexpected mp3 ms: {ms}");
    }
}
