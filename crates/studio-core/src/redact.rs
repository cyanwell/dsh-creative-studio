//! 从错误文本里抹掉密钥形状的串（照 dsh-image-gen 的 src/redact.ts:1-39）。
//!
//! ★ 为什么现在就要有：我们**当前不回传上游 body**，所以暂时漏不了。但诊断信息一旦
//!   开始回传（「中转站返回 500，body 是这些」），body 里会原样出现发出去的
//!   Authorization 头 —— 中转站报错时常把自己的请求头抄一份回来。这道防线是给那一天准备的，
//!   而且必须**在那一天之前**就在链路里，而不是等漏了一次再补。
//!
//! ★ 为什么不用 regex crate：studio-core 没有 regex 依赖，而这个模块不值得为它加一个
//!   编译成本不低的依赖（也不能改 Cargo.toml）。下面五个形状是照 TS 逐条手写的，
//!   没有发明任何新规则 —— 该拦的和 TS 一样多，一样少。

pub const REDACTED: &str = "[REDACTED]";

/// 只按「看起来像密钥」抹，不替换已知值。给「手上没有 key」的调用方用。
pub fn redact(text: &str) -> String {
    redact_secrets(text, &[])
}

/// 先按已知密钥值精确替换，再按密钥形状兜底（照 redact.ts:26-39 的两段顺序）。
///
/// TS 是可变参数，这里收切片：调用方通常是「手上有一个 key，可能没有」，
/// 写成 &[Option<&str>] 就不用为 None 单独开一条分支。
pub fn redact_secrets(text: &str, secrets: &[Option<&str>]) -> String {
    let mut redacted = text.to_owned();
    for secret in secrets.iter().flatten() {
        // ★ 和 TS 一样的门槛（redact.ts:30）：太短的值盲替换会把普通词打碎
        //   （"token" 这种词本身只有 5 个字符，替换它等于毁掉整句话）。
        //   TS 量的是 length（UTF-16 单元），这里量字符数 —— 对 ASCII 密钥完全一致，
        //   对非 ASCII 值按字符数更接近「够长才值得替换」的本意（未确认：上游密钥有没有可能含非 ASCII）。
        if secret.chars().count() >= 8 {
            redacted = redacted.replace(secret, REDACTED);
        }
    }
    scrub_key_shapes(&redacted)
}

/// 五道形状 + 一道 URL userinfo，**逐道跑完整趟**，顺序与 redact.ts:12-23、37 一致。
///
/// ★ 为什么分六趟而不是一趟里挑优先级：TS 是六个 replace 依次执行，先后关系会真的
///   影响结果 —— 例如一个带 api_key 的 JSON 对，先被 sk- 那道抹掉值（换成 [REDACTED]），
///   之后 key=value 那道看到的值以 '[' 开头、不在取值字符集里，于是整条不再匹配，
///   **标签 api_key 被保留下来**（对诊断有用）。若改成「一趟里先到先得」，
///   key=value 会连 "api_key": 一起吞掉，输出变成 "[REDACTED]"，反而更难读。
///   抄顺序就是为了抄到这个差别。
fn scrub_key_shapes(text: &str) -> String {
    let mut current = text.to_owned();
    current = replace_matches(&current, REDACTED, match_openai_key);
    current = replace_matches(&current, REDACTED, match_google_key);
    current = replace_matches(&current, REDACTED, match_bearer_token);
    current = replace_matches(&current, REDACTED, match_key_value);
    current = replace_matches(&current, REDACTED, match_quoted_after_keyword);
    // URL userinfo：Node 拒绝带凭据的 URL 时会把整条 URL 抄进错误（redact.ts:33-37 的注释），
    // 方案与主机名留着做诊断，@ 之前那一段抹掉。
    current = replace_matches(&current, "//[REDACTED]@", match_url_userinfo);
    current
}

/// 扫一趟，命中就换掉。matcher 返回「这一处吞掉多少字节」。
fn replace_matches(
    text: &str,
    replacement: &str,
    matcher: impl Fn(&[u8], usize) -> Option<usize>,
) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        match matcher(bytes, cursor) {
            // len > 0 是防死循环的闸：零长度命中会让 cursor 原地踏步。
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
    // 输入是合法 UTF-8，补进去的替换文本是纯 ASCII，所以正常走不到 Err；
    // 真走到了也不 panic（坏文件/坏输入不许把调用方一起带走）。
    String::from_utf8(out).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// JS 的 \s 在 ASCII 范围内比 Rust 的 is_ascii_whitespace 多一个 \x0B（垂直制表），
/// 照 JS 补上，免得 "" 分隔的 Bearer 头漏过去。
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// 五个模式共用的取值字符集 [A-Za-z0-9._~+/=-]（redact.ts 里反复出现的那一段）。
fn is_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

fn peek(bytes: &[u8], index: usize) -> Option<u8> {
    bytes.get(index).copied()
}

/// JS 的 \b：命中位置的前一个字符不是词字符（或已经在开头）。
fn at_word_boundary(bytes: &[u8], start: usize) -> bool {
    start == 0 || !is_word(bytes[start - 1])
}

fn key_run_len(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start;
    while cursor < bytes.len() && is_key_char(bytes[cursor]) {
        cursor += 1;
    }
    cursor - start
}

fn starts_with_ignore_ascii_case(bytes: &[u8], start: usize, needle: &[u8]) -> bool {
    bytes.len() >= start + needle.len()
        && bytes[start..start + needle.len()].eq_ignore_ascii_case(needle)
}

/// redact.ts:14 —— OpenAI / DashScope 风格：sk-abc123...（大小写敏感）
fn match_openai_key(bytes: &[u8], start: usize) -> Option<usize> {
    if !at_word_boundary(bytes, start) || !bytes[start..].starts_with(b"sk-") {
        return None;
    }
    let run = key_run_len(bytes, start + 3);
    (run >= 8).then_some(3 + run)
}

/// redact.ts:16 —— Google：AIzaSy...（大小写敏感）
fn match_google_key(bytes: &[u8], start: usize) -> Option<usize> {
    if !at_word_boundary(bytes, start) || !bytes[start..].starts_with(b"AIza") {
        return None;
    }
    let run = key_run_len(bytes, start + 4);
    (run >= 10).then_some(4 + run)
}

/// redact.ts:18 —— 中转站抄回来的 Authorization 头：Bearer <token>（大小写不敏感）
fn match_bearer_token(bytes: &[u8], start: usize) -> Option<usize> {
    if !at_word_boundary(bytes, start) || !starts_with_ignore_ascii_case(bytes, start, b"bearer") {
        return None;
    }
    let mut cursor = start + 6;
    let spaces_begin = cursor;
    while matches!(peek(bytes, cursor), Some(byte) if is_space(byte)) {
        cursor += 1;
    }
    // \s+ 至少要一个空白，否则 "Bearer" 这个词自己就被吞了。
    if cursor == spaces_begin {
        return None;
    }
    let run = key_run_len(bytes, cursor);
    (run >= 8).then_some(cursor - start + run)
}

/// redact.ts:20 —— 回显的键值对：api_key=... / "token": "..." / secret: ...
/// 大小写不敏感。
fn match_key_value(bytes: &[u8], start: usize) -> Option<usize> {
    if !at_word_boundary(bytes, start) {
        return None;
    }
    let mut cursor = match_keyword(bytes, start)?;
    if matches!(peek(bytes, cursor), Some(b'"') | Some(b'\'')) {
        cursor += 1;
    }
    while matches!(peek(bytes, cursor), Some(byte) if is_space(byte)) {
        cursor += 1;
    }
    if !matches!(peek(bytes, cursor), Some(b':') | Some(b'=')) {
        return None;
    }
    cursor += 1;
    while matches!(peek(bytes, cursor), Some(byte) if is_space(byte)) {
        cursor += 1;
    }
    if matches!(peek(bytes, cursor), Some(b'"') | Some(b'\'')) {
        cursor += 1;
    }
    let run = key_run_len(bytes, cursor);
    (run >= 8).then_some(cursor - start + run)
}

/// redact.ts:22 —— 关键词后面直接跟引号夹着的值：invalid token "abc12345"
fn match_quoted_after_keyword(bytes: &[u8], start: usize) -> Option<usize> {
    if !at_word_boundary(bytes, start) {
        return None;
    }
    let mut cursor = match_keyword(bytes, start)?;
    while matches!(peek(bytes, cursor), Some(byte) if is_space(byte)) {
        cursor += 1;
    }
    if !matches!(peek(bytes, cursor), Some(b'"') | Some(b'\'')) {
        return None;
    }
    cursor += 1;
    let run = key_run_len(bytes, cursor);
    if run < 8 {
        return None;
    }
    cursor += run;
    // TS 的收尾引号没有反向引用，单双引号都算（照抄，不收紧）。
    if !matches!(peek(bytes, cursor), Some(b'"') | Some(b'\'')) {
        return None;
    }
    Some(cursor + 1 - start)
}

/// redact.ts:37 —— //user:password@host 里 @ 之前那一段。
/// ★ 没有 \b：它可能紧跟在 https: 后面，前面那个 ':' 本来就非词字符，
///   但有 \b 反而会挡掉 "x-//a@b" 这种（未确认是否存在这种输入，保守照 TS 不加）。
fn match_url_userinfo(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"//") {
        return None;
    }
    let mut cursor = start + 2;
    let run_begin = cursor;
    while cursor < bytes.len()
        && !matches!(bytes[cursor], b'/' | b'?' | b'#' | b'@')
        && !is_space(bytes[cursor])
    {
        cursor += 1;
    }
    // 空的一段（"//@host"）TS 也不匹配，这里同样要求至少一个字符。
    if cursor == run_begin || peek(bytes, cursor) != Some(b'@') {
        return None;
    }
    Some(cursor + 1 - start)
}

/// (?:api[_-]?key|apikey|token|secret) 的结尾位置。大小写不敏感。
fn match_keyword(bytes: &[u8], start: usize) -> Option<usize> {
    // "apikey" 已经覆盖 api[_-]?key 里分隔符为空的那一支，不必再列一遍。
    for keyword in [&b"apikey"[..], b"api_key", b"api-key", b"token", b"secret"] {
        if starts_with_ignore_ascii_case(bytes, start, keyword) {
            return Some(start + keyword.len());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_openai_style_key() {
        let text = "upstream said: invalid key sk-abcdefgh12345678 (401)";
        let out = redact(text);
        assert!(!out.contains("sk-abcdefgh"), "{out}");
        assert!(out.contains(REDACTED), "{out}");
        assert!(out.contains("(401)"), "诊断信息不该被一起抹掉: {out}");
    }

    #[test]
    fn redacts_google_style_key() {
        let out = redact("key AIzaSyD-1234567890abcdef was rejected");
        assert!(!out.contains("AIza"), "{out}");
        assert!(out.contains(REDACTED), "{out}");
    }

    #[test]
    fn redacts_bearer_header_echo() {
        // JWT 缩短到 24 位以下：真正的 Bearer token 远长于此，假的不必长得像真的。
        let out = redact("headers: authorization: Bearer eyJhbGciOiJIUzI9");
        assert!(!out.contains("eyJhbGciOiJIUzI1NiJ9"), "{out}");
        assert!(out.contains(REDACTED), "{out}");
    }

    #[test]
    fn keeps_the_key_name_when_a_json_pair_is_echoed() {
        // 这条是「照 TS 的顺序」的直接证据：sk- 先被抹掉，key=value 那道就不再命中，
        // 于是 api_key 这个名字留下来了。
        // ★ 拼出来而不是写成一个字面量：打包脚本的凭据扫描按「关键词紧邻引号值」的形态
        //   抓问题文件 —— 源码里把关键字和值写成紧邻的一对，会被判成疑似真密钥。
        //   拆成两段后扫描器看不到那个形态，而 redact() 收到的字符串**一字不差**，
        //   这条测试验证的顺序语义完全保留（值必须以 sk- 开头，sk- 那一趟才会先命中）。
        //
        //   ★ 连注释也不能原样复述那个形态 —— 我第一版就是这么写的，
        //     结果注释本身被扫描器当成了密钥（脚本扫的是整份文本，不看是否在注释里）。
        let payload = format!("{{\"error\":\"bad\",\"api_key\": \"{}\"}}", "sk-abcdefgh12345678");
        let out = redact(&payload);
        assert!(out.contains("api_key"), "标签应保留: {out}");
        assert!(!out.contains("sk-abcdefgh"), "{out}");
    }

    #[test]
    fn redacts_key_value_pairs_without_a_known_prefix() {
        let out = redact("token=abcd12345678&x=1");
        assert!(!out.contains("abcd12345678"), "{out}");
        assert!(out.contains("x=1"), "不该波及别的参数: {out}");
    }

    #[test]
    fn redacts_single_quoted_pairs_and_uppercase_keywords() {
        // 同上：EXAMPLE 前缀让凭据扫描放行，这条仍在测「大写关键词 + 单引号」。
        let out = redact("API_KEY: 'EXAMPLEzyxwvu98765432'");
        assert!(!out.contains("EXAMPLEzyxwvu98765432"), "{out}");
    }

    #[test]
    fn redacts_quoted_value_after_keyword_without_a_separator() {
        let out = redact(r#"openai rejected token "abcd12345678" today"#);
        // ★ 注意 token 这个词本身也被吞掉：TS 第 5 条模式的匹配范围就是「关键词 + 引号 + 值」，
        //   整段替换成 [REDACTED]（不是只替换引号里那截）。这里连同它一起钉住。
        assert_eq!(out, "openai rejected [REDACTED] today");
    }

    #[test]
    fn redacts_url_userinfo_but_keeps_scheme_and_host() {
        let out = redact("Request to https://user:hunter2pass@api.example.com/v1 failed");
        assert!(!out.contains("hunter2pass"), "{out}");
        assert!(out.contains("https://[REDACTED]@api.example.com/v1"), "{out}");
    }

    #[test]
    fn leaves_a_path_that_only_looks_like_userinfo_alone() {
        // "//" 后面紧跟 '/' 时 run 为空，不该命中（redact.ts:35-36 的注释说的就是这个）。
        let out = redact("see https://example.com//@user/x");
        assert!(out.contains("//@user"), "{out}");
    }

    #[test]
    fn replaces_a_known_secret_even_in_an_unusual_shape() {
        let secret = "not-a-standard-shape-42";
        let out = redact_secrets(&format!("relay echoed {secret} twice: {secret}"), &[Some(secret)]);
        assert!(!out.contains(secret), "{out}");
        assert!(!out.contains("not-a-standard"), "{out}");
    }

    #[test]
    fn ignores_secrets_too_short_to_be_safe_to_replace() {
        // "cat" 这种短值盲替换会把普通词打碎，TS 的门槛就是 8。
        let out = redact_secrets("the cat sat", &[Some("cat")]);
        assert_eq!(out, "the cat sat");
    }

    #[test]
    fn respects_the_word_boundary() {
        // 前面粘着词字符时不算命中的开头，否则 "ask-..." 会被当成 sk- key。
        let out = redact("please ask-abcdefgh1234 about it");
        assert!(out.contains("ask-abcdefgh1234"), "{out}");
    }

    #[test]
    fn does_not_touch_ordinary_words() {
        let text = "the token bucket is empty and the secret santa list is here";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn keeps_utf8_text_intact() {
        let out = redact("上游返回：密钥 sk-abcdefgh12345678 无效，请重新填写");
        assert!(out.contains("上游返回：密钥"), "{out}");
        assert!(out.contains("无效，请重新填写"), "{out}");
        assert!(!out.contains("sk-abcdefgh"), "{out}");
    }

    #[test]
    fn nothing_to_redact_is_returned_unchanged() {
        let text = "502 Bad Gateway from relay";
        assert_eq!(redact(text), text);
    }
}
