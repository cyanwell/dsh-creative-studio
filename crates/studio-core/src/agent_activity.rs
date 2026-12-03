use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Mutex;
use uuid::Uuid;

/// 内存中最多保留的 Agent 共创活动条数（环形有界队列）。
pub const MAX_ACTIVITY_ENTRIES: usize = 200;

const PATH_REDACTED: &str = "[PATH]";
const MAX_SUMMARY_CHARS: usize = 240;
const MAX_FIELD_CHARS: usize = 128;

/// Unix 常见绝对路径根前缀（用于在保留普通 URL 路径的前提下精准识别本地系统绝对路径）。
const UNIX_ABS_ROOT_PREFIXES: [&str; 15] = [
    "Users/",
    "home/",
    "root/",
    "etc/",
    "var/",
    "tmp/",
    "opt/",
    "mnt/",
    "Volumes/",
    "private/",
    "System/",
    "Library/",
    "Applications/",
    "srv/",
    "proc/",
];

/// 单条 Agent 共创实时活动记录，用于在桌面端「Agent 共创实况舱」展示并支持一键定位。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentActivityEntry {
    pub id: String,
    pub seq: u64,
    pub timestamp: String,
    /// 来源通道："mcp-http" | "agent-api" | "desktop"
    pub source: String,
    /// 工具名，如 "studio_video_project"、"studio_midi_project"、"studio_generate_image"
    pub tool: String,
    /// 动作名，如 "edit"、"undo"、"send_to_video"、"create"
    pub action: String,
    /// 简体中文人话摘要，如 "向视频工程添加了 2 条月光转场"
    pub summary: String,
    /// 可选跳转目标类型："gallery" | "canvas" | "video" | "midi" | "storyboard" | "profile"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<String>,
    /// 可选跳转目标 ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub ok: bool,
    pub duration_ms: u64,
}

#[derive(Debug, Default)]
struct Inner {
    next_seq: u64,
    entries: VecDeque<AgentActivityEntry>,
}

/// 线程安全、有界环形（上限 [`MAX_ACTIVITY_ENTRIES`]）、自动脱敏的 Agent 共创活动账本。
#[derive(Debug, Default)]
pub struct AgentActivityLog {
    inner: Mutex<Inner>,
}

impl AgentActivityLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一条 Agent 共创活动。
    ///
    /// 所有字符串字段均会先经过密钥与本地绝对路径脱敏及长度裁剪，确保绝不留存任何凭据或本机绝对路径。
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        source: impl Into<String>,
        tool: impl Into<String>,
        action: impl Into<String>,
        summary: impl Into<String>,
        target_kind: Option<String>,
        target_id: Option<String>,
        ok: bool,
        duration_ms: u64,
    ) -> AgentActivityEntry {
        let source = sanitize_field(&source.into(), MAX_FIELD_CHARS, "agent-api");
        let tool = sanitize_field(&tool.into(), MAX_FIELD_CHARS, "unknown");
        let action = sanitize_field(&action.into(), MAX_FIELD_CHARS, "invoke");
        let summary = sanitize_summary(&summary.into());
        let target_kind = target_kind
            .as_deref()
            .and_then(|value| sanitize_optional_field(value, MAX_FIELD_CHARS));
        let target_id = target_id
            .as_deref()
            .and_then(|value| sanitize_target_id(value, MAX_FIELD_CHARS));

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.next_seq = inner.next_seq.saturating_add(1);
        let entry = AgentActivityEntry {
            id: Uuid::new_v4().to_string(),
            seq: inner.next_seq,
            timestamp: Utc::now().to_rfc3339(),
            source,
            tool,
            action,
            summary,
            target_kind,
            target_id,
            ok,
            duration_ms,
        };
        if inner.entries.len() >= MAX_ACTIVITY_ENTRIES {
            inner.entries.pop_front();
        }
        inner.entries.push_back(entry.clone());
        entry
    }

    /// 按最新在前顺序返回最近活动；提供 `since_seq` 时仅返回序号严格大于游标的增量条目。
    pub fn list_recent(&self, limit: usize, since_seq: Option<u64>) -> Vec<AgentActivityEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let capped_limit = limit.min(MAX_ACTIVITY_ENTRIES);
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .entries
            .iter()
            .rev()
            .filter(|entry| since_seq.is_none_or(|cursor| entry.seq > cursor))
            .take(capped_limit)
            .cloned()
            .collect()
    }

    /// 返回当前已分配的最新事件序号（初始为 0，单调递增）。
    pub fn latest_seq(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_seq
    }

    /// 清空当前缓存的活动条目（保留单调递增序号水位，防止前端 `since_seq` 增量轮询丢消息）。
    pub fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.entries.clear();
    }
}

/// 对任意活动文本执行凭据脱敏、本地绝对路径脱敏与控制字符清洗。
pub fn sanitize_activity_text(raw: &str) -> String {
    let collapsed = collapse_control_chars(raw);
    let secrets_scrubbed = scrub_extra_tokens(&crate::redact::redact(&collapsed));
    let paths_scrubbed = scrub_local_paths(&secrets_scrubbed);
    paths_scrubbed.trim().to_owned()
}

fn sanitize_summary(raw: &str) -> String {
    let cleaned = sanitize_activity_text(raw);
    if cleaned.is_empty() {
        return "完成了一次共创操作".to_owned();
    }
    truncate_chars(&cleaned, MAX_SUMMARY_CHARS)
}

fn sanitize_field(raw: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned = sanitize_activity_text(raw);
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        truncate_chars(&cleaned, max_chars)
    }
}

fn sanitize_optional_field(raw: &str, max_chars: usize) -> Option<String> {
    let cleaned = sanitize_activity_text(raw);
    if cleaned.is_empty() {
        None
    } else {
        Some(truncate_chars(&cleaned, max_chars))
    }
}

fn sanitize_target_id(raw: &str, max_chars: usize) -> Option<String> {
    let cleaned = sanitize_activity_text(raw);
    if cleaned.is_empty() {
        return None;
    }
    // 禁止将任何路径形态写入 targetId，即使是非典型相对/盘符路径也不放行。
    if cleaned.contains('\\')
        || cleaned.starts_with('/')
        || cleaned.starts_with("~/")
        || looks_like_drive_prefix(&cleaned)
    {
        return Some(PATH_REDACTED.to_owned());
    }
    Some(truncate_chars(&cleaned, max_chars))
}

fn looks_like_drive_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn collapse_control_chars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if ch.is_control() {
            continue;
        } else {
            prev_space = ch == ' ';
            out.push(ch);
        }
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

/// 在 `crate::redact::redact` 基础上补充常见令牌前缀（GitHub/Slack/Basic Auth）的脱敏。
fn scrub_extra_tokens(text: &str) -> String {
    let mut current = text.to_owned();
    current = replace_byte_matches(&current, crate::redact::REDACTED, match_prefixed_token);
    current = replace_byte_matches(&current, crate::redact::REDACTED, match_basic_auth);
    current
}

fn match_prefixed_token(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && is_word_byte(bytes[start - 1]) {
        return None;
    }
    const PREFIXES: [&[u8]; 7] = [
        b"ghp_",
        b"gho_",
        b"ghu_",
        b"ghs_",
        b"xoxb-",
        b"xoxp-",
        b"hf_",
    ];
    for prefix in PREFIXES {
        if bytes[start..].starts_with(prefix) {
            let mut cursor = start + prefix.len();
            while cursor < bytes.len() && is_token_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor - (start + prefix.len()) >= 8 {
                return Some(cursor - start);
            }
        }
    }
    None
}

fn match_basic_auth(bytes: &[u8], start: usize) -> Option<usize> {
    if start > 0 && is_word_byte(bytes[start - 1]) {
        return None;
    }
    if bytes.len() < start + 6 || !bytes[start..start + 6].eq_ignore_ascii_case(b"basic ") {
        return None;
    }
    let mut cursor = start + 6;
    while cursor < bytes.len() && bytes[cursor] == b' ' {
        cursor += 1;
    }
    let token_start = cursor;
    while cursor < bytes.len() && is_token_byte(bytes[cursor]) {
        cursor += 1;
    }
    (cursor - token_start >= 12).then_some(cursor - start)
}

/// 抹除文本中的本地绝对路径：
/// - `file://...` URI
/// - Windows 扩展路径 `\\?\...` 与 UNC 路径 `\\server\share\...`
/// - Windows 盘符路径 `C:\...`、`D:/...`
/// - Unix 家目录路径 `~/...` 与常见系统绝对路径 `/Users/...`、`/home/...`、`/etc/...` 等
fn scrub_local_paths(text: &str) -> String {
    let mut current = text.to_owned();
    current = replace_byte_matches(&current, PATH_REDACTED, match_file_uri);
    current = replace_byte_matches(&current, PATH_REDACTED, match_windows_unc_or_verbatim_path);
    current = replace_byte_matches(&current, PATH_REDACTED, match_windows_drive_path);
    current = replace_byte_matches(&current, PATH_REDACTED, match_unix_home_path);
    current = replace_byte_matches(&current, PATH_REDACTED, match_unix_root_path);
    current
}

fn replace_byte_matches(
    text: &str,
    replacement: &str,
    matcher: impl Fn(&[u8], usize) -> Option<usize>,
) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        match matcher(bytes, cursor) {
            Some(len) if len > 0 => {
                out.extend_from_slice(replacement.as_bytes());
                cursor += len;
            }
            _ => {
                out.push(bytes[cursor]);
                cursor += 1;
            }
        }
    }
    String::from_utf8(out)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

fn is_path_boundary_before(bytes: &[u8], start: usize) -> bool {
    if start == 0 {
        return true;
    }
    let prev = bytes[start - 1];
    prev.is_ascii_whitespace()
        || matches!(
            prev,
            b'"' | b'\'' | b'`' | b'(' | b'[' | b'{' | b'<' | b'=' | b',' | b';' | b':'
        )
        // 允许紧跟在中文标点或 UTF-8 多字节字符之后（如 "导出到C:\..."）
        || prev >= 0x80
}

fn consume_path_span(bytes: &[u8], mut cursor: usize) -> usize {
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if byte.is_ascii_whitespace()
            || matches!(
                byte,
                b'"' | b'\'' | b'`' | b')' | b']' | b'}' | b'>' | b',' | b';' | b'|'
            )
        {
            break;
        }
        // 在常见全角中文标点处停止，避免吞掉后半句中文摘要。
        if byte == 0xEF || byte == 0xE3 {
            if let Ok(rest) = std::str::from_utf8(&bytes[cursor..]) {
                if let Some(ch) = rest.chars().next() {
                    if matches!(
                        ch,
                        '，' | '。' | '；' | '：' | '！' | '？' | '）' | '】' | '》' | '、' | '”'
                            | '’'
                    ) {
                        break;
                    }
                }
            }
        }
        cursor += 1;
    }
    cursor
}

fn match_file_uri(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.len() < start + 7 || !bytes[start..start + 7].eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let end = consume_path_span(bytes, start + 7);
    (end > start + 7).then_some(end - start)
}

fn match_windows_unc_or_verbatim_path(bytes: &[u8], start: usize) -> Option<usize> {
    if !is_path_boundary_before(bytes, start) {
        return None;
    }
    if bytes.len() < start + 4 || &bytes[start..start + 2] != b"\\\\" {
        return None;
    }
    let next = bytes[start + 2];
    if next == b'?' && bytes.get(start + 3) == Some(&b'\\') {
        let end = consume_path_span(bytes, start + 4);
        return (end > start + 4).then_some(end - start);
    }
    if next.is_ascii_alphanumeric() || next == b'.' {
        let end = consume_path_span(bytes, start + 2);
        // UNC 路径至少应含一段 `\\host\share` 分隔符
        if bytes[start + 2..end].contains(&b'\\') {
            return Some(end - start);
        }
    }
    None
}

fn match_windows_drive_path(bytes: &[u8], start: usize) -> Option<usize> {
    if !is_path_boundary_before(bytes, start) {
        return None;
    }
    if bytes.len() < start + 3 {
        return None;
    }
    if !bytes[start].is_ascii_alphabetic() || bytes[start + 1] != b':' {
        return None;
    }
    if !matches!(bytes[start + 2], b'\\' | b'/') {
        return None;
    }
    let end = consume_path_span(bytes, start + 3);
    Some(end - start)
}

fn match_unix_home_path(bytes: &[u8], start: usize) -> Option<usize> {
    if !is_path_boundary_before(bytes, start) {
        return None;
    }
    if bytes.len() < start + 3 || &bytes[start..start + 2] != b"~/" {
        return None;
    }
    let end = consume_path_span(bytes, start + 2);
    (end > start + 2).then_some(end - start)
}

fn match_unix_root_path(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes[start] != b'/' || !is_path_boundary_before(bytes, start) {
        return None;
    }
    // 跳过协议分隔符 `://` 里的斜杠，避免误伤普通 URL
    if start >= 1 && bytes[start - 1] == b'/' {
        return None;
    }
    let rest = &bytes[start + 1..];
    let matched_prefix = UNIX_ABS_ROOT_PREFIXES
        .iter()
        .any(|prefix| rest.starts_with(prefix.as_bytes()));
    if !matched_prefix {
        return None;
    }
    let end = consume_path_span(bytes, start + 1);
    (end > start + 1).then_some(end - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_at_200_and_orders_latest_first() {
        let log = AgentActivityLog::new();
        assert_eq!(log.latest_seq(), 0);
        assert!(log.list_recent(20, None).is_empty());

        for idx in 1..=235u64 {
            let entry = log.record(
                "mcp-http",
                "studio_video_project",
                "edit",
                format!("第 {idx} 次视频剪辑操作"),
                Some("video".into()),
                Some(format!("proj-{idx}")),
                true,
                idx,
            );
            assert_eq!(entry.seq, idx);
        }

        assert_eq!(log.latest_seq(), 235);
        let all = log.list_recent(500, None);
        assert_eq!(all.len(), MAX_ACTIVITY_ENTRIES);
        assert_eq!(all.first().expect("first").seq, 235);
        assert_eq!(all.last().expect("last").seq, 36);
        assert_eq!(all[0].summary, "第 235 次视频剪辑操作");
        assert_eq!(all[MAX_ACTIVITY_ENTRIES - 1].summary, "第 36 次视频剪辑操作");
    }

    #[test]
    fn incremental_since_seq_limit_and_clear_preserve_monotonic_cursor() {
        let log = AgentActivityLog::new();
        for idx in 1..=5u64 {
            log.record(
                "agent-api",
                "studio_midi_project",
                "send_to_video",
                format!("注入配乐节拍 {idx}"),
                Some("midi".into()),
                Some(format!("midi-{idx}")),
                true,
                15,
            );
        }

        let delta = log.list_recent(10, Some(3));
        assert_eq!(delta.len(), 2);
        assert_eq!(delta[0].seq, 5);
        assert_eq!(delta[1].seq, 4);

        let limited = log.list_recent(1, Some(2));
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].seq, 5);

        assert!(log.list_recent(10, Some(5)).is_empty());
        assert!(log.list_recent(0, None).is_empty());

        log.clear();
        assert!(log.list_recent(10, None).is_empty());
        assert_eq!(log.latest_seq(), 5);

        let next = log.record(
            "desktop",
            "studio_storyboard",
            "assemble",
            "重新装配分镜工程",
            Some("storyboard".into()),
            Some("sb-1".into()),
            true,
            42,
        );
        assert_eq!(next.seq, 6);
        let after_clear = log.list_recent(10, Some(5));
        assert_eq!(after_clear.len(), 1);
        assert_eq!(after_clear[0].seq, 6);
    }

    #[test]
    fn redacts_keys_tokens_and_absolute_paths_across_fields() {
        let log = AgentActivityLog::new();
        let fake_sk = format!("{}{}", "sk-", "demo1234567890abcd");
        let fake_google = format!("{}{}", "AIza", "DemoKey1234567890");
        let fake_bearer = format!("{} {}", "Bearer", "eyJdemoTokenPayload123");
        let win_path = format!("{}\\{}\\{}", "C:", "work", "sample\\frame.png");
        let unc_path = format!("\\\\{}\\{}\\{}", "filesrv", "share", "clip.mp4");
        let unix_path = format!("/{}/{}/{}", "Users", "demo", "exports/final.mp4");

        let summary = format!(
            "使用 {fake_sk} 与 {fake_google} 鉴权 {fake_bearer}，导出到 {win_path}、{unc_path} 及 {unix_path} 完成"
        );
        let entry = log.record(
            "mcp-http",
            "studio_generate_image",
            "create",
            summary,
            Some("gallery".into()),
            Some(win_path.clone()),
            true,
            88,
        );

        assert!(!entry.summary.contains(&fake_sk), "{}", entry.summary);
        assert!(!entry.summary.contains(&fake_google), "{}", entry.summary);
        assert!(
            !entry.summary.contains("eyJdemoTokenPayload123"),
            "{}",
            entry.summary
        );
        assert!(!entry.summary.contains(&win_path), "{}", entry.summary);
        assert!(!entry.summary.contains(&unc_path), "{}", entry.summary);
        assert!(!entry.summary.contains(&unix_path), "{}", entry.summary);
        assert!(entry.summary.contains(crate::redact::REDACTED));
        assert!(entry.summary.contains(PATH_REDACTED));
        assert!(entry.summary.contains("完成"));
        assert_eq!(entry.target_id.as_deref(), Some(PATH_REDACTED));
    }

    #[test]
    fn entry_serializes_in_camel_case_and_omits_none_targets() {
        let log = AgentActivityLog::new();
        let entry = log.record(
            "mcp-http",
            "studio_video_project",
            "undo",
            "撤回上一次转场编辑",
            None,
            None,
            true,
            12,
        );
        let value = serde_json::to_value(&entry).expect("serialize entry");
        let obj = value.as_object().expect("json object");
        assert!(obj.contains_key("durationMs"));
        assert!(!obj.contains_key("duration_ms"));
        assert!(!obj.contains_key("targetKind"));
        assert!(!obj.contains_key("targetId"));

        let with_target = log.record(
            "agent-api",
            "studio_storyboard",
            "assemble",
            "分镜一键成片完成",
            Some("video".into()),
            Some("vp-001".into()),
            true,
            120,
        );
        let value2 = serde_json::to_value(&with_target).expect("serialize entry with target");
        assert_eq!(value2["targetKind"], "video");
        assert_eq!(value2["targetId"], "vp-001");
        let round_trip: AgentActivityEntry =
            serde_json::from_value(value2).expect("deserialize entry");
        assert_eq!(round_trip, with_target);
    }
}
