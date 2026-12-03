//! 公网图片下载 + SSRF 防护（语义照 public-image-download.ts）。
//!
//! 为什么这条边界必须存在：上游（DashScope / 各类图床）回给我们的是一串它写进 JSON 的
//! URL，那串东西不受我们控制。只要它回 http://127.0.0.1:8080/admin 或
//! http://169.254.169.254/latest/meta-data/，我们照着请求，就等于把服务端当跳板 ——
//! 这是 SSRF 的教科书形态。所以判定和下载必须长在一起，不能留给调用方自觉。
//!
//! 三层，缺一层都有洞：
//! 1. URL 层：只许 https（http 需显式开启）、不许 userinfo、不许 fragment、端口白名单。
//! 2. 地址层：先解析、再校验、校验通过后钉扎那个 IP。
//!    不钉扎就有 DNS rebinding：第一次解析是公网，真正连的时候又变成 127.0.0.1。
//! 3. 传输层：不跟随重定向。reqwest 默认会跟 10 跳，一跳就能从公网跳到内网。
//!
//! 判定逻辑尽量做成纯函数（is_public_ip / parse_checked），这样能单测，
//! 不需要真的发一次网络请求去证明「内网被挡住了」。

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thiserror::Error;

/// 上游给回的地址长度上限（和 image_adapters 原有的 2048 对齐）。
const MAX_URL_BYTES: usize = 2048;

/// 一次下载的默认字节上限。上游成品图通常 1–8 MiB，16 MiB 留足余量又挡住「无限流」。
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 默认超时。
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// 超时的硬上限：调用方填多大的数都不会超过它 —— 一条坏地址不许长期占着连接。
const MAX_TIMEOUT_MS: u64 = 120_000;

/// 流式大媒体（视频 / 动图）下载的字节硬上限：256 MiB。
pub const MAX_MEDIA_BYTES: usize = 256 * 1024 * 1024;

/// 流式大媒体下载的超时硬上限：5 分钟（300_000 ms）。
pub const MAX_MEDIA_TIMEOUT_MS: u64 = 300_000;

/// 媒体下载手动重定向的最多跳数（每一跳都重新执行完整 SSRF 与 DNS 钉扎校验）。
const MAX_MEDIA_REDIRECTS: usize = 5;

// ─────────────────────────────── 错误 ───────────────────────────────

/// 失败的原因分五类，刻意不糊成一个字符串：
/// 「地址不合法」是上游给了坏数据，「目标是内网」是有人在试图越权，
/// 「解析失败」「下载失败」是网络问题，「太大」是资源保护 —— 四种处置方式完全不同
/// （前两类该直接失败并留痕，后三类可以重试或换源）。
#[derive(Debug, Error)]
pub enum SsrfError {
    /// 地址本身不合规矩：协议、凭据、片段、端口、结构。
    #[error("图片地址不合法：{0}")]
    InvalidUrl(String),
    /// 地址语法没问题，但指向内网 / 保留段。这是被拦下的越权目标，不是网络故障。
    #[error("图片地址指向内网或保留地址：{0}")]
    BlockedAddress(String),
    /// 域名解析失败或超时。
    #[error("图片地址解析失败：{0}")]
    DnsFailed(String),
    /// 实际读到的字节数超过上限。
    #[error("图片超过上限 {limit} 字节")]
    TooLarge { limit: usize },
    /// 连上了但没拿到可用响应：连接错误、非 2xx、读中断。
    #[error("下载图片失败：{0}")]
    Download(String),
}

impl SsrfError {
    /// 稳定的小写标识，给调用方做分类日志 / 映射，不用去 match Display 文本。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidUrl(_) => "invalid_url",
            Self::BlockedAddress(_) => "blocked_address",
            Self::DnsFailed(_) => "dns_failed",
            Self::TooLarge { .. } => "too_large",
            Self::Download(_) => "download",
        }
    }
}

/// 流式媒体下载错误类型别名，与底层 `SsrfError` 保持同一错误体系。
pub type DownloadError = SsrfError;

// ─────────────────────────────── 地址黑名单 ───────────────────────────────

/// 目标主机：要么本身就是 IP 字面量，要么需要解析的域名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetHost {
    Ip(IpAddr),
    Domain(String),
}

impl TargetHost {
    /// 只用于错误信息 —— 这里只想要一个人类看得懂的标识。
    pub fn label(&self) -> String {
        match self {
            Self::Ip(ip) => ip.to_string(),
            Self::Domain(name) => name.clone(),
        }
    }
}

/// IPv4 拒绝表（逐条对齐 TS 侧 denied4）。
/// 前缀长度直接写出来而不是手算掩码：掩码算错一位就是整段放行，而这种错肉眼看不出来。
const DENIED_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),       // 「本网络」，含 0.0.0.0
    (Ipv4Addr::new(10, 0, 0, 0), 8),      // 私网 A
    (Ipv4Addr::new(100, 64, 0, 0), 10),   // CGNAT：不是我的内网，但也不该由服务端去请求
    (Ipv4Addr::new(127, 0, 0, 0), 8),     // 回环
    (Ipv4Addr::new(169, 254, 0, 0), 16),  // 链路本地；169.254.169.254 是各家云元数据服务
    (Ipv4Addr::new(172, 16, 0, 0), 12),   // 私网 B（172.16–172.31）
    (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF 协议分配
    (Ipv4Addr::new(192, 0, 2, 0), 24),    // TEST-NET-1
    (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 中继（已废弃）
    (Ipv4Addr::new(192, 168, 0, 0), 16),  // 私网 C
    (Ipv4Addr::new(198, 18, 0, 0), 15),   // 基准测试 198.18/15
    (Ipv4Addr::new(198, 51, 100, 0), 24), // TEST-NET-2
    (Ipv4Addr::new(203, 0, 113, 0), 24),  // TEST-NET-3
    (Ipv4Addr::new(224, 0, 0, 0), 4),     // 组播
    (Ipv4Addr::new(240, 0, 0, 0), 4),     // 保留 + 广播 255.255.255.255
];

/// IPv6 采用「先划圈再挖坑」：只放行 2000::/3（全球单播），再挖掉保留块。
/// 这一个前提顺手就挡住了回环 ::1、唯一本地 fc00::/7、链路本地 fe80::/10，
/// 以及 IPv4 映射段 ::ffff:0:0/96 —— 否则 ::ffff:127.0.0.1 就是个直通内网的洞。
const GLOBAL_V6: ([u16; 8], u32) = ([0x2000, 0, 0, 0, 0, 0, 0, 0], 3);

const DENIED_V6: &[([u16; 8], u32)] = &[
    ([0x2001, 0x0000, 0, 0, 0, 0, 0, 0], 23), // IETF 协议分配（含 Teredo 2001::/32）
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32), // 文档用
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),      // 6to4
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),      // 文档用（RFC 9637）
];

fn in_v4(ip: Ipv4Addr, base: Ipv4Addr, bits: u32) -> bool {
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(base) & mask)
}

fn in_v6(ip: Ipv6Addr, base: [u16; 8], bits: u32) -> bool {
    let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
    let mut base_bits = 0u128;
    for segment in base {
        base_bits = (base_bits << 16) | u128::from(segment);
    }
    (u128::from(ip) & mask) == (base_bits & mask)
}

fn is_denied_v4(ip: Ipv4Addr) -> bool {
    DENIED_V4.iter().any(|(base, bits)| in_v4(ip, *base, *bits))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    // IPv4 映射地址理论上到不了这里（::ffff:0:0/96 不在 2000::/3 里），
    // 但显式写出来 —— 靠「推理出到不了」来保证安全，等于把安全交给未来的某次重构。
    if let Some(v4) = ip.to_ipv4_mapped() {
        return !is_denied_v4(v4);
    }
    in_v6(ip, GLOBAL_V6.0, GLOBAL_V6.1)
        && !DENIED_V6.iter().any(|(base, bits)| in_v6(ip, *base, *bits))
}

/// 纯函数：这个 IP 允不允许被请求。
/// 「公网」在这里是白名单式定义 —— 不认识的一律先当内部处理，不做乐观假设。
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !is_denied_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

/// Clash / Mihomo / Sing-box 在 TUN Fake-IP 模式下会通过本地 DNS 给所有域名分发 `198.18.0.0/15` 虚拟地址。
/// 本函数仅用于在显式启用 `allow_fake_ip_domain` 且目标为 HTTPS 域名（非 IP 字面量）时识别该地址段，
/// 因为后续 HTTPS 仍会严格校验证书与主机名，且真实的 `127/10/172.16/192.168/169.254` 等内网段仍然完全封死。
fn is_tunnel_fake_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if in_v4(v4, Ipv4Addr::new(198, 18, 0, 0), 15))
}

fn is_resolved_ip_allowed(ip: IpAddr, host: &TargetHost, allow_fake_ip_https: bool) -> bool {
    if is_public_ip(ip) {
        return true;
    }
    allow_fake_ip_https && matches!(host, TargetHost::Domain(_)) && is_tunnel_fake_ip(ip)
}

// ─────────────────────────────── URL 检查 ───────────────────────────────

/// 已经过 URL 层检查的目标。
#[derive(Debug, Clone)]
pub struct CheckedUrl {
    pub url: reqwest::Url,
    pub host: TargetHost,
    pub port: u16,
}

/// 纯函数：把字符串变成「可以拿去下载」的地址，或者说明它为什么不行。
///
/// allow_http 默认应当传 false：TS 侧只允许 https，我们跟随；
/// 保留 http 这个口子是因为某些自建图床只给 http —— 但开启它必须是调用方的显式决定，
/// 不能靠某天「顺手放开」。
pub fn parse_checked(value: &str, allow_http: bool) -> Result<CheckedUrl, SsrfError> {
    // 注意：所有错误信息都不回显原始字符串。地址里可能带 user:pass@，
    // 错误信息会进日志和 API 响应，回显等于把凭据抄了一遍。
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SsrfError::InvalidUrl("地址是空的".into()));
    }
    if trimmed.len() > MAX_URL_BYTES {
        return Err(SsrfError::InvalidUrl(format!("地址超过 {MAX_URL_BYTES} 字符")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SsrfError::InvalidUrl("地址里有控制字符".into()));
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err(SsrfError::InvalidUrl("地址里有空白字符".into()));
    }

    let url = reqwest::Url::parse(trimmed)
        .map_err(|error| SsrfError::InvalidUrl(format!("URL 解析失败（{error}）")))?;

    let scheme = url.scheme();
    let default_port = match scheme {
        "https" => 443,
        "http" if allow_http => 80,
        "http" => {
            return Err(SsrfError::InvalidUrl(
                "只允许 https（http 需调用方显式开启）".into(),
            ));
        }
        other => return Err(SsrfError::InvalidUrl(format!("不允许的协议 {other}"))),
    };

    if !url.username().is_empty() || url.password().is_some() {
        return Err(SsrfError::InvalidUrl(
            "地址里带凭据（user:pass@host）".into(),
        ));
    }
    if url.fragment().is_some() {
        return Err(SsrfError::InvalidUrl("地址里带 #片段".into()));
    }
    // 端口只允许协议默认值：图片 CDN 不会跑在非标端口上，而
    // 8080 / 9090 / 2375 这类口子正是内网管理面、代理、Docker 的地盘。
    // 代价极低，收益是整整一类 SSRF 直接消失。
    let port = url.port().unwrap_or(default_port);
    if port != default_port {
        return Err(SsrfError::InvalidUrl(format!(
            "{scheme} 只允许默认端口 {default_port}，收到 {port}"
        )));
    }

    let host_str = url
        .host_str()
        .ok_or_else(|| SsrfError::InvalidUrl("地址里没有主机名".into()))?;
    // url 对 IPv6 的序列化带方括号（[::1]），剥掉再解析。
    let bare = host_str
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_str);
    if bare.is_empty() {
        return Err(SsrfError::InvalidUrl("主机名是空的".into()));
    }
    if bare.contains('%') {
        return Err(SsrfError::InvalidUrl("主机名里有百分号转义".into()));
    }

    let host = match bare.parse::<IpAddr>() {
        Ok(ip) => TargetHost::Ip(ip),
        Err(_) => {
            // 127.1、2130706433、0x7f000001 这些形式 getaddrinfo 都认，
            // 但它们不是合法域名。url 已按 WHATWG 把这类数字形式归一成点分十进制
            // （归一结果走上面的 Ip 分支），所以走到这里末段还是纯数字，就说明有诈。
            let last_label = bare.rsplit('.').next().unwrap_or(bare);
            if !last_label.is_empty() && last_label.chars().all(|c| c.is_ascii_digit()) {
                return Err(SsrfError::InvalidUrl(
                    "主机名末段是纯数字，按域名解析有歧义".into(),
                ));
            }
            if bare.len() > 253 {
                return Err(SsrfError::InvalidUrl("主机名过长".into()));
            }
            TargetHost::Domain(bare.to_ascii_lowercase())
        }
    };

    // IP 字面量在这里就能判死，不必等到解析之后。
    if let TargetHost::Ip(ip) = &host {
        if !is_public_ip(*ip) {
            return Err(SsrfError::BlockedAddress(format!("{ip} 是内网或保留地址")));
        }
    }

    Ok(CheckedUrl { url, host, port })
}

// ─────────────────────────────── 解析 + 钉扎 ───────────────────────────────

/// 解析域名到一组 IP。
///
/// 为什么用 std 线程 + 轮询而不是 tokio::task::spawn_blocking：本 crate 的
/// tokio 只声明了 time feature，spawn_blocking 属于 rt，在 studio-core 自己的
/// feature 集合里不可用（靠依赖统一「蹭」到 rt 是能编过的，但那属于借来的能力，
/// 别人改一次依赖就断）。**未确认**：极端情况下（DNS 服务器彻底不回包）会残留一个
/// 解析线程直到系统 getaddrinfo 自己放弃；这里已经用预算把等待截住，不影响调用方返回。
async fn resolve_domain(name: &str, port: u16, budget: Duration) -> Result<Vec<IpAddr>, SsrfError> {
    let slot: Arc<Mutex<Option<Result<Vec<IpAddr>, String>>>> = Arc::new(Mutex::new(None));
    let spawned = {
        let slot = Arc::clone(&slot);
        let name = name.to_string();
        std::thread::Builder::new().name("ssrf-dns".into()).spawn(move || {
            let outcome = (name.as_str(), port)
                .to_socket_addrs()
                .map(|iter| iter.map(|addr| addr.ip()).collect::<Vec<IpAddr>>())
                .map_err(|error| error.to_string());
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(outcome);
            }
        })
    };
    spawned.map_err(|error| SsrfError::DnsFailed(format!("起解析线程失败（{error}）")))?;

    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let ready = match slot.lock() {
            Ok(guard) => match &*guard {
                Some(result) => Some(result.clone()),
                None => None,
            },
            Err(_) => return Err(SsrfError::DnsFailed("解析线程状态失效".into())),
        };
        match ready {
            Some(Ok(addrs)) => {
                if addrs.is_empty() {
                    return Err(SsrfError::DnsFailed(format!("{name} 没有解析到任何地址")));
                }
                return Ok(addrs);
            }
            Some(Err(detail)) => return Err(SsrfError::DnsFailed(format!("{name}：{detail}"))),
            None => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(SsrfError::DnsFailed(format!("{name} 解析超时")));
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// 解析目标，并且要求所有解析结果都是公网地址。
///
/// 为什么是「所有」而不是「至少一个」：一个域名同时解析出公网地址和 127.0.0.1 时，
/// 「至少一个公网」等于允许连到 127.0.0.1 —— 而连接器从不保证先试哪一个。
async fn resolve_checked(
    host: &TargetHost,
    port: u16,
    budget: Duration,
    allow_fake_ip_https: bool,
) -> Result<Vec<SocketAddr>, SsrfError> {
    let addresses = match host {
        TargetHost::Ip(ip) => vec![*ip],
        TargetHost::Domain(name) => resolve_domain(name, port, budget).await?,
    };
    let mut pinned = Vec::with_capacity(addresses.len());
    for ip in addresses {
        if !is_resolved_ip_allowed(ip, host, allow_fake_ip_https) {
            return Err(SsrfError::BlockedAddress(format!(
                "{} 解析到内网或保留地址 {ip}",
                host.label()
            )));
        }
        pinned.push(SocketAddr::new(ip, port));
    }
    Ok(pinned)
}

// ─────────────────────────────── 下载 ───────────────────────────────

/// 下载参数。默认值见 DownloadOptions::default。
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub max_bytes: usize,
    pub timeout_ms: u64,
    /// 是否允许 http。默认 false —— 跟随 TS 侧「只收 https」的口径。
    pub allow_http: bool,
    /// 仅当 `allow_http == false` 且目标为域名时，允许本地代理 TUN Fake-IP（`198.18.0.0/15`）。
    /// IP 字面量与真实内网段仍完全拦截。默认 `false`。
    pub allow_fake_ip_domain: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            allow_http: false,
            allow_fake_ip_domain: false,
        }
    }
}

/// 下载一张公网图片，返回（字节, content-type）。
///
/// 只允许 https（443）。需要 http 时用 download_public_image_with 显式开启。
pub async fn download_public_image(
    url: &str,
    max_bytes: usize,
    timeout_ms: u64,
) -> Result<(Vec<u8>, String), SsrfError> {
    let options = DownloadOptions {
        max_bytes,
        timeout_ms,
        allow_http: false,
        allow_fake_ip_domain: false,
    };
    download_public_image_with(url, &options).await
}

/// 带完整参数的版本。
pub async fn download_public_image_with(
    url: &str,
    options: &DownloadOptions,
) -> Result<(Vec<u8>, String), SsrfError> {
    if options.max_bytes == 0 {
        return Err(SsrfError::InvalidUrl("字节上限必须大于 0".into()));
    }
    let budget = Duration::from_millis(options.timeout_ms.clamp(1, MAX_TIMEOUT_MS));
    let checked = parse_checked(url, options.allow_http)?;
    let allow_fake_ip_https =
        options.allow_fake_ip_domain && !options.allow_http && checked.url.scheme() == "https";
    let pinned = resolve_checked(&checked.host, checked.port, budget, allow_fake_ip_https).await?;

    let mut builder = reqwest::Client::builder()
        // ① 不跟随重定向。默认策略最多跟 10 跳，一跳就够从公网跳到 127.0.0.1。
        .redirect(reqwest::redirect::Policy::none())
        // ② 关掉系统代理。走代理时请求根本不经过我们钉住的套接字，钉扎等于白做，
        //    真正被请求的那个内网地址也由代理去解析 —— 那条路我们看不见也管不着。
        .no_proxy()
        .timeout(budget)
        .connect_timeout(budget);

    // ③ 钉扎：把域名直接绑到已校验的 IP 上，reqwest 连接时不再自己解析一次。
    //    这一步是 DNS rebinding 的唯一解 —— 只校验不钉扎等于没校验。
    if let TargetHost::Domain(name) = &checked.host {
        builder = builder.resolve_to_addrs(name, &pinned);
    }

    let client = builder
        .build()
        .map_err(|error| SsrfError::Download(format!("构造 HTTP 客户端失败（{error}）")))?;

    let response = tokio::time::timeout(budget, client.get(checked.url.clone()).send())
        .await
        .map_err(|_| SsrfError::Download("请求超时".into()))?
        .map_err(|error| SsrfError::Download(describe_reqwest(&error)))?;

    let status = response.status();
    if !status.is_success() {
        return Err(SsrfError::Download(format!("HTTP {}", status.as_u16())));
    }

    // 提前看一眼 content-length 只是为了早点放弃；真正的限额靠下面的累计。
    if let Some(length) = response.content_length() {
        if length > options.max_bytes as u64 {
            return Err(SsrfError::TooLarge {
                limit: options.max_bytes,
            });
        }
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let mut response = response;
    let mut body: Vec<u8> = Vec::with_capacity(64 * 1024);
    loop {
        let chunk = tokio::time::timeout(budget, response.chunk())
            .await
            .map_err(|_| SsrfError::Download("读取响应超时".into()))?
            .map_err(|error| SsrfError::Download(format!("读取响应失败（{error}）")))?;
        let Some(chunk) = chunk else { break };
        // 分块累计而不是信 content-length：那个头可以撒谎，也可以干脆没有。
        if body.len() + chunk.len() > options.max_bytes {
            return Err(SsrfError::TooLarge {
                limit: options.max_bytes,
            });
        }
        body.extend_from_slice(&chunk);
    }

    if body.is_empty() {
        return Err(SsrfError::Download("响应是空的".into()));
    }
    Ok((body, content_type))
}

/// 把 reqwest 的错误压成一句人话，同时保住「超时 / 连不上 / 其它」这个区分。
fn describe_reqwest(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "连接或读取超时".to_string()
    } else if error.is_connect() {
        format!("连不上目标服务器（{error}）")
    } else if error.is_body() || error.is_decode() {
        format!("响应体读取中断（{error}）")
    } else {
        error.to_string()
    }
}

// ─────────────────────────── 流式大媒体落盘下载 ───────────────────────────

/// 流式落盘下载完成后的媒体文件描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedMediaFile {
    pub media_type: String,
    pub bytes: u64,
}

/// 临时文件自动清理守卫：只要未显式 disarm，在任意提前返回路径上自动删除临时分片文件。
/// 注意调用点必须先声明守卫、再打开文件句柄，确保在 Windows 上先关闭句柄再删文件。
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// 通过文件前 32 字节魔数识别常见视频与图像容器格式。
///
/// 支持：MP4（`ftyp`）、MOV（`ftypqt  `）、WebM（`1A 45 DF A3`）、GIF、PNG、JPEG、WebP。
pub fn sniff_media_mime(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        if &header[8..12] == b"qt  " {
            return Some("video/quicktime");
        }
        return Some("video/mp4");
    }
    if header.len() >= 4 && header[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some("video/webm");
    }
    if header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if header.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if header.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn normalize_content_type(raw: Option<&str>) -> Option<String> {
    raw.map(|value| {
        value
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    })
    .filter(|value| !value.is_empty())
}

fn verify_media_type(
    header: &[u8],
    header_content_type: Option<&str>,
) -> Result<String, DownloadError> {
    let ct = normalize_content_type(header_content_type);
    let sniffed = sniff_media_mime(header).or_else(|| {
        // 兼容极少数不含 ftyp 头的经典 QuickTime MOV 容器（以 moov/wide/mdat/free atom 开头）
        if header.len() >= 8
            && matches!(&header[4..8], b"moov" | b"wide" | b"mdat" | b"free")
            && ct.as_deref() == Some("video/quicktime")
        {
            Some("video/quicktime")
        } else {
            None
        }
    });

    let Some(detected) = sniffed else {
        let ct_label = ct.as_deref().unwrap_or("unknown");
        return Err(DownloadError::Download(format!(
            "下载内容不是受支持的媒体格式（Content-Type: {ct_label}）"
        )));
    };

    if let Some(ref declared) = ct {
        let is_generic_binary = matches!(
            declared.as_str(),
            "application/octet-stream" | "binary/octet-stream" | "application/binary"
        );
        if !is_generic_binary {
            let detected_video = detected.starts_with("video/");
            let declared_video = declared.starts_with("video/") || declared == "application/mp4";
            let detected_image = detected.starts_with("image/");
            let declared_image = declared.starts_with("image/");
            if !((detected_video && declared_video) || (detected_image && declared_image)) {
                return Err(DownloadError::Download(format!(
                    "响应 Content-Type（{declared}）与实际媒体魔数（{detected}）不匹配"
                )));
            }
        }
    }

    Ok(detected.to_owned())
}

/// 将已校验的 `reqwest::Response` 流式逐块写入目标路径（绝不整包读入内存）。
///
/// 写盘采用「同目录 `.part` 临时文件 + 魔数与 Content-Type 核验 + 原子 `rename`」，
/// 超限、超时、I/O 错误或格式不合法都会立即中止并彻底清理临时文件。
pub(crate) async fn stream_response_to_file(
    mut response: reqwest::Response,
    dest: &Path,
    max_bytes: usize,
    deadline: tokio::time::Instant,
) -> Result<DownloadedMediaFile, DownloadError> {
    if max_bytes == 0 {
        return Err(DownloadError::InvalidUrl("字节上限必须大于 0".into()));
    }

    if let Some(length) = response.content_length() {
        if length > max_bytes as u64 {
            return Err(DownloadError::TooLarge { limit: max_bytes });
        }
    }

    let declared_content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| DownloadError::Download(format!("创建落盘目录失败（{error}）")))?;
        }
    }

    let base_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("media");
    let tmp_path = dest.with_file_name(format!(
        ".{base_name}.{}.part",
        uuid::Uuid::new_v4().simple()
    ));

    // 先声明 guard，后打开 writer：逆序 drop 保证 Windows 先关闭句柄再删除临时文件。
    let mut guard = TempFileGuard::new(tmp_path.clone());

    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|error| DownloadError::Download(format!("创建临时文件失败（{error}）")))?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);

    let mut header_buf: Vec<u8> = Vec::with_capacity(32);
    let mut total_bytes: u64 = 0;

    loop {
        let chunk = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| DownloadError::Download("读取媒体响应超时".into()))?
            .map_err(|error| DownloadError::Download(format!("读取媒体响应失败（{error}）")))?;
        let Some(chunk) = chunk else {
            break;
        };
        let next_total = total_bytes.saturating_add(chunk.len() as u64);
        if next_total > max_bytes as u64 {
            drop(writer);
            return Err(DownloadError::TooLarge { limit: max_bytes });
        }
        if header_buf.len() < 32 {
            let need = (32 - header_buf.len()).min(chunk.len());
            header_buf.extend_from_slice(&chunk[..need]);
        }
        writer
            .write_all(&chunk)
            .map_err(|error| DownloadError::Download(format!("写入媒体文件失败（{error}）")))?;
        total_bytes = next_total;
    }

    if total_bytes == 0 {
        drop(writer);
        return Err(DownloadError::Download("响应是空的".into()));
    }

    writer
        .flush()
        .map_err(|error| DownloadError::Download(format!("刷新媒体文件缓冲失败（{error}）")))?;
    drop(writer);

    let media_type = verify_media_type(&header_buf, declared_content_type.as_deref())?;

    fs::rename(&tmp_path, dest)
        .map_err(|error| DownloadError::Download(format!("原子落盘失败（{error}）")))?;
    guard.disarm();

    Ok(DownloadedMediaFile {
        media_type,
        bytes: total_bytes,
    })
}

/// 安全流式下载公网大媒体（视频 / 动图 / 图像）到磁盘路径 `dest`。
///
/// 复用全部既有 SSRF 防护：
/// - URL 合法性校验（HTTPS 默认强制、禁止凭据/片段/非默认端口）
/// - DNS 先解析后校验并钉扎 IP（`is_public_ip` + 可选 HTTPS 域名 `allow_fake_ip_domain`）
/// - 最多 5 跳手动重定向，每一跳均重新执行完整 SSRF 与 DNS 钉扎，且禁止 HTTPS 降级到 HTTP
/// - 通过 `response.chunk().await` 逐块流式写入临时文件，超限立即中断并清理临时文件
/// - 嗅探前 32 字节魔数并核验 `Content-Type` 后再原子落盘
pub async fn download_public_media_to_file(
    url: &str,
    dest: &Path,
    max_bytes: usize,
    timeout_ms: u64,
    options: DownloadOptions,
) -> Result<DownloadedMediaFile, DownloadError> {
    if max_bytes == 0 {
        return Err(DownloadError::InvalidUrl("字节上限必须大于 0".into()));
    }
    let effective_max_bytes = max_bytes.min(MAX_MEDIA_BYTES);
    let total_budget = Duration::from_millis(timeout_ms.clamp(1, MAX_MEDIA_TIMEOUT_MS));
    let deadline = tokio::time::Instant::now() + total_budget;

    let mut current_url = url.to_owned();
    let mut hops = 0usize;
    let mut prev_was_https = false;

    let response = loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(DownloadError::Download("媒体下载请求超时".into()));
        }
        let remaining = deadline.saturating_duration_since(now);

        let checked = parse_checked(&current_url, options.allow_http)?;
        if prev_was_https && checked.url.scheme() != "https" {
            return Err(DownloadError::InvalidUrl(
                "禁止从 https 重定向降级到非 https 地址".into(),
            ));
        }
        let allow_fake_ip_https =
            options.allow_fake_ip_domain && !options.allow_http && checked.url.scheme() == "https";
        let pinned =
            resolve_checked(&checked.host, checked.port, remaining, allow_fake_ip_https).await?;

        let connect_budget = remaining.min(Duration::from_secs(30));
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(remaining)
            .connect_timeout(connect_budget);

        if let TargetHost::Domain(name) = &checked.host {
            builder = builder.resolve_to_addrs(name, &pinned);
        }

        let client = builder
            .build()
            .map_err(|error| DownloadError::Download(format!("构造 HTTP 客户端失败（{error}）")))?;

        let response = tokio::time::timeout_at(deadline, client.get(checked.url.clone()).send())
            .await
            .map_err(|_| DownloadError::Download("媒体下载请求超时".into()))?
            .map_err(|error| DownloadError::Download(describe_reqwest(&error)))?;

        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if hops >= MAX_MEDIA_REDIRECTS {
                return Err(DownloadError::Download(format!(
                    "重定向次数超过上限（最多 {MAX_MEDIA_REDIRECTS} 跳）"
                )));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| DownloadError::Download("重定向响应缺少合法 Location 头".into()))?;
            let next_url = checked
                .url
                .join(location)
                .map_err(|error| DownloadError::InvalidUrl(format!("重定向地址解析失败（{error}）")))?;
            prev_was_https = prev_was_https || checked.url.scheme() == "https";
            current_url = next_url.to_string();
            hops += 1;
            continue;
        }

        if !status.is_success() {
            return Err(DownloadError::Download(format!("HTTP {}", status.as_u16())));
        }

        break response;
    };

    stream_response_to_file(response, dest, effective_max_bytes, deadline).await
}

// ─────────────────────────────── 测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn check(value: &str) -> Result<CheckedUrl, SsrfError> {
        parse_checked(value, false)
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("测试里的 IP 字面量应当合法")
    }

    #[test]
    fn loopback_v4_is_blocked() {
        assert!(!is_public_ip(ip("127.0.0.1")));
        assert!(!is_public_ip(ip("127.255.255.254")));
        assert!(matches!(
            check("https://127.0.0.1/a.png"),
            Err(SsrfError::BlockedAddress(_))
        ));
    }

    #[test]
    fn loopback_v6_is_blocked() {
        assert!(!is_public_ip(ip("::1")));
        assert!(matches!(
            check("https://[::1]/a.png"),
            Err(SsrfError::BlockedAddress(_))
        ));
    }

    #[test]
    fn private_networks_are_blocked() {
        // A 段
        assert!(!is_public_ip(ip("10.0.0.1")));
        assert!(!is_public_ip(ip("10.255.255.255")));
        // B 段（172.16–172.31 才是私网，172.15 与 172.32 不是）
        assert!(!is_public_ip(ip("172.16.0.1")));
        assert!(!is_public_ip(ip("172.31.255.254")));
        assert!(is_public_ip(ip("172.15.0.1")));
        assert!(is_public_ip(ip("172.32.0.1")));
        // C 段
        assert!(!is_public_ip(ip("192.168.1.1")));
    }

    #[test]
    fn link_local_and_cloud_metadata_are_blocked() {
        assert!(!is_public_ip(ip("169.254.1.1")));
        // 云元数据服务：SSRF 最经典的靶子
        assert!(!is_public_ip(ip("169.254.169.254")));
        // http 会先被协议层拦下，https 才轮到地址层 —— 两层都必须挡得住
        assert!(matches!(
            check("http://169.254.169.254/latest/meta-data/"),
            Err(SsrfError::InvalidUrl(_))
        ));
        assert!(matches!(
            check("https://169.254.169.254/latest/meta-data/"),
            Err(SsrfError::BlockedAddress(_))
        ));
    }

    #[test]
    fn reserved_and_multicast_are_blocked() {
        assert!(!is_public_ip(ip("0.0.0.0")));
        assert!(!is_public_ip(ip("100.64.0.1")));
        assert!(!is_public_ip(ip("192.0.0.1")));
        assert!(!is_public_ip(ip("192.0.2.1")));
        assert!(!is_public_ip(ip("192.88.99.1")));
        assert!(!is_public_ip(ip("198.18.0.1")));
        assert!(!is_public_ip(ip("198.51.100.1")));
        assert!(!is_public_ip(ip("203.0.113.1")));
        assert!(!is_public_ip(ip("224.0.0.1")));
        assert!(!is_public_ip(ip("255.255.255.255")));
    }

    #[test]
    fn public_addresses_are_allowed() {
        for address in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",            // example.com 的老地址
            "172.32.0.1",               // 私网 B 段之外的邻居
            "2606:4700:4700::1111",     // Cloudflare
            "2a00:1450:4001:81b::200e", // Google
        ] {
            assert!(is_public_ip(ip(address)), "{address} 应当放行");
        }
        assert!(check("https://8.8.8.8/a.png").is_ok());
    }

    #[test]
    fn ipv6_special_ranges_are_blocked() {
        for address in [
            "::",                 // 未指定
            "::1",                // 回环
            "::ffff:127.0.0.1",   // IPv4 映射，直通内网的洞
            "::ffff:10.0.0.1",    // 同上
            "fe80::1",            // 链路本地
            "fc00::1",            // 唯一本地
            "fd12:3456::1",       // 唯一本地
            "2001:db8::1",        // 文档用
            "2001::1",            // IETF 协议分配 / Teredo
            "2002::1",            // 6to4
            "3fff::1",            // 文档用（RFC 9637）
            "ff02::1",            // 组播
        ] {
            assert!(!is_public_ip(ip(address)), "{address} 应当被拦");
        }
    }

    #[test]
    fn userinfo_is_rejected() {
        assert!(matches!(
            check("https://user:pass@example.com/a.png"),
            Err(SsrfError::InvalidUrl(_))
        ));
        assert!(matches!(
            check("https://user@example.com/a.png"),
            Err(SsrfError::InvalidUrl(_))
        ));
    }

    #[test]
    fn non_http_schemes_are_rejected() {
        for value in [
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a.png",
            "gopher://example.com/a",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
            "//example.com/a.png", // 协议相对：没有 scheme
        ] {
            assert!(
                matches!(check(value), Err(SsrfError::InvalidUrl(_))),
                "{value} 应当被拒"
            );
        }
    }

    #[test]
    fn fragment_is_rejected() {
        assert!(matches!(
            check("https://example.com/a.png#frag"),
            Err(SsrfError::InvalidUrl(_))
        ));
    }

    #[test]
    fn port_must_be_the_scheme_default() {
        // 显式写 443 与不写等价
        assert_eq!(check("https://example.com:443/a.png").unwrap().port, 443);
        assert_eq!(check("https://example.com/a.png").unwrap().port, 443);
        for value in [
            "https://example.com:8443/a.png",
            "https://example.com:8080/a.png",
            "https://example.com:2375/a.png", // Docker API
            "https://example.com:22/a.png",
        ] {
            assert!(
                matches!(check(value), Err(SsrfError::InvalidUrl(_))),
                "{value} 应当被端口策略拒掉"
            );
        }
    }

    #[test]
    fn http_requires_explicit_opt_in() {
        assert!(matches!(
            check("http://example.com/a.png"),
            Err(SsrfError::InvalidUrl(_))
        ));
        let allowed = parse_checked("http://example.com/a.png", true).expect("显式开启后应当通过");
        assert_eq!(allowed.port, 80);
        // 开启 http 不等于放开端口
        assert!(matches!(
            parse_checked("http://example.com:8080/a.png", true),
            Err(SsrfError::InvalidUrl(_))
        ));
    }

    #[test]
    fn numeric_looking_hosts_cannot_smuggle_an_address() {
        // 这几种写法 getaddrinfo 都认成 127.0.0.1 或内网地址。
        // 具体落到哪个分支不重要（url 归一后走 Ip 判定，或末段纯数字被拒），
        // 重要的是「不允许」。
        for value in [
            "https://2130706433/a.png",        // 127.0.0.1 的十进制整型
            "https://0x7f000001/a.png",        // 十六进制
            "https://127.1/a.png",             // 省略段
            "https://0.0.0.0/a.png",           // 未指定地址
            "https://127.0.0.1.nip.io/a.png",  // 末段不是数字，靠地址层拦
        ] {
            match parse_checked(value, true) {
                Ok(checked) => {
                    if let TargetHost::Ip(address) = checked.host {
                        assert!(!is_public_ip(address), "{value} 解析成了内网地址");
                    }
                }
                Err(_) => {}
            }
        }
        // 至少这几条要确实被 URL 层直接拒掉
        assert!(parse_checked("https://2130706433/a.png", true).is_err());
        assert!(parse_checked("https://0x7f000001/a.png", true).is_err());
        assert!(parse_checked("https://127.1/a.png", true).is_err());
    }

    #[test]
    fn domain_hosts_are_classified_as_domains() {
        let checked = check("https://Example.COM/a.png").expect("应当通过");
        assert_eq!(checked.host, TargetHost::Domain("example.com".into()));
        assert_eq!(checked.port, 443);
        assert_eq!(checked.url.as_str(), "https://example.com/a.png");
    }

    #[test]
    fn localhost_style_names_survive_url_layer_but_die_at_address_layer() {
        // localhost 是合法域名，URL 层放行是对的；挡住它的是地址层。
        // 这条测试盯的是「别把安全性寄托在名字长得像内网上」。
        let checked = check("https://localhost/a.png").expect("URL 层应当放行");
        assert_eq!(checked.host, TargetHost::Domain("localhost".into()));
        // 解析结果由系统给出，这里只断言判定函数本身：
        assert!(!is_public_ip(ip("127.0.0.1")));
    }

    #[test]
    fn error_kinds_are_distinguishable() {
        let invalid = check("ftp://example.com/a.png").unwrap_err();
        let blocked = check("https://10.0.0.1/a.png").unwrap_err();
        assert_eq!(invalid.kind(), "invalid_url");
        assert_eq!(blocked.kind(), "blocked_address");
        // 错误信息不回显原始地址（可能带凭据）
        assert!(!invalid.to_string().contains("ftp://"));
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        assert!(matches!(check(""), Err(SsrfError::InvalidUrl(_))));
        assert!(matches!(check("   "), Err(SsrfError::InvalidUrl(_))));
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(matches!(check(&long), Err(SsrfError::InvalidUrl(_))));
        assert!(matches!(
            check("https://example.com/a b.png"),
            Err(SsrfError::InvalidUrl(_))
        ));
    }

    #[tokio::test]
    async fn zero_byte_limit_is_rejected_before_any_network() {
        // 0 上限等于「什么都不许下」，那是调用方写错了；
        // 这个分支必须在解析和建连之前返回，否则一个写错的参数会变成一次真实请求。
        let options = DownloadOptions {
            max_bytes: 0,
            ..DownloadOptions::default()
        };
        let outcome = download_public_image_with("https://example.com/a.png", &options).await;
        assert!(matches!(outcome, Err(SsrfError::InvalidUrl(_))));
    }

    #[test]
    fn fake_ip_domain_exemption_stays_confined_to_https_domain_resolution() {
        let domain = TargetHost::Domain("cdn.example.com".into());
        let literal = TargetHost::Ip(ip("198.18.1.14"));
        // 默认严格模式拒绝 198.18.0.0/15
        assert!(!is_resolved_ip_allowed(ip("198.18.1.14"), &domain, false));
        // 显式启用 Fake-IP + HTTPS 域名才放行 198.18.0.0/15
        assert!(is_resolved_ip_allowed(ip("198.18.1.14"), &domain, true));
        assert!(is_resolved_ip_allowed(ip("198.19.255.254"), &domain, true));
        // IP 字面量、内网、回环、元数据地址在任何情况下仍必须拦截
        assert!(!is_resolved_ip_allowed(ip("198.18.1.14"), &literal, true));
        assert!(matches!(
            parse_checked("https://198.18.1.14/a.png", false),
            Err(SsrfError::BlockedAddress(_))
        ));
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fc00::1",
        ] {
            assert!(
                !is_resolved_ip_allowed(ip(blocked), &domain, true),
                "{blocked} 即便在 Fake-IP 模式下也必须拦截"
            );
        }
    }

    #[test]
    fn sniff_media_mime_detects_all_supported_video_and_image_formats() {
        // MP4 (ftypisom)
        assert_eq!(
            sniff_media_mime(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00"),
            Some("video/mp4")
        );
        // MOV (ftypqt  )
        assert_eq!(
            sniff_media_mime(b"\x00\x00\x00\x14ftypqt  \x20\x05\x03\x00"),
            Some("video/quicktime")
        );
        // WebM (EBML header 1A 45 DF A3)
        assert_eq!(
            sniff_media_mime(&[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81]),
            Some("video/webm")
        );
        // GIF
        assert_eq!(sniff_media_mime(b"GIF89a\x01\x00\x01\x00"), Some("image/gif"));
        assert_eq!(sniff_media_mime(b"GIF87a\x01\x00\x01\x00"), Some("image/gif"));
        // PNG
        assert_eq!(
            sniff_media_mime(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"),
            Some("image/png")
        );
        // JPEG
        assert_eq!(
            sniff_media_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
            Some("image/jpeg")
        );
        // WebP
        assert_eq!(
            sniff_media_mime(b"RIFF\x24\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );
        // HTML 错误页必须拒认
        assert_eq!(sniff_media_mime(b"<!DOCTYPE html><html>404</html>"), None);
    }

    #[test]
    fn verify_media_type_accepts_octet_stream_and_rejects_mismatched_types() {
        let mp4_head = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00";
        assert_eq!(
            verify_media_type(mp4_head, Some("video/mp4; charset=binary")).unwrap(),
            "video/mp4"
        );
        assert_eq!(
            verify_media_type(mp4_head, Some("application/octet-stream")).unwrap(),
            "video/mp4"
        );
        assert_eq!(verify_media_type(mp4_head, None).unwrap(), "video/mp4");
        // HTML 伪装或类型大类冲突必须拦截
        assert!(verify_media_type(mp4_head, Some("text/html")).is_err());
        assert!(verify_media_type(mp4_head, Some("image/png")).is_err());
        assert!(verify_media_type(b"<html>error</html>", Some("video/mp4")).is_err());
    }

    #[tokio::test]
    async fn download_public_media_to_file_blocks_private_loopback_and_metadata_targets() {
        let temp_dir = std::env::temp_dir().join(format!(
            "studio-ssrf-media-blocked-{}",
            uuid::Uuid::new_v4()
        ));
        let dest = temp_dir.join("out.mp4");

        for blocked_url in [
            "https://127.0.0.1/video.mp4",
            "https://[::1]/video.mp4",
            "https://10.0.0.8/video.mp4",
            "https://172.16.0.9/video.mp4",
            "https://192.168.1.2/video.mp4",
            "https://169.254.169.254/latest/meta-data/",
        ] {
            let err = download_public_media_to_file(
                blocked_url,
                &dest,
                MAX_MEDIA_BYTES,
                5_000,
                DownloadOptions {
                    allow_http: false,
                    allow_fake_ip_domain: true,
                    ..DownloadOptions::default()
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, DownloadError::BlockedAddress(_)),
                "{blocked_url} 必须被 BlockedAddress 拦截，实际：{err:?}"
            );
        }

        // 未开启 allow_http 时拒绝 http 协议；非默认端口也必须被拒
        assert!(matches!(
            download_public_media_to_file(
                "http://example.com/video.mp4",
                &dest,
                MAX_MEDIA_BYTES,
                5_000,
                DownloadOptions::default(),
            )
            .await,
            Err(DownloadError::InvalidUrl(_))
        ));
        assert!(matches!(
            download_public_media_to_file(
                "https://example.com:8443/video.mp4",
                &dest,
                MAX_MEDIA_BYTES,
                5_000,
                DownloadOptions::default(),
            )
            .await,
            Err(DownloadError::InvalidUrl(_))
        ));
        assert!(!dest.exists(), "被拦截的请求不得创建任何落盘文件");
    }

    #[tokio::test]
    async fn stream_response_to_file_streams_chunks_and_commits_atomically() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut payload = Vec::new();
        payload.extend_from_slice(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2");
        payload.extend_from_slice(&vec![0xABu8; 64 * 1024]);
        let expected = payload.clone();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            socket.write_all(head.as_bytes()).await.unwrap();
            // 分成多块发送以验证真正逐块流式落盘
            for chunk in payload.chunks(4096) {
                let size_line = format!("{:x}\r\n", chunk.len());
                socket.write_all(size_line.as_bytes()).await.unwrap();
                socket.write_all(chunk).await.unwrap();
                socket.write_all(b"\r\n").await.unwrap();
            }
            socket.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let temp_dir = std::env::temp_dir().join(format!(
            "studio-ssrf-media-ok-{}",
            uuid::Uuid::new_v4()
        ));
        let dest = temp_dir.join("clip.mp4");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .get(format!("http://{addr}/clip.mp4"))
            .send()
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let outcome = stream_response_to_file(response, &dest, 1024 * 1024, deadline)
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(outcome.media_type, "video/mp4");
        assert_eq!(outcome.bytes, expected.len() as u64);
        assert_eq!(fs::read(&dest).unwrap(), expected);

        // 验证同目录没有残留 .part 临时文件
        let entries: Vec<String> = fs::read_dir(&temp_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["clip.mp4".to_string()]);
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn stream_response_to_file_aborts_when_exceeding_max_bytes_and_cleans_temp_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // 故意不给 Content-Length（chunked），迫使客户端在流式读取中途触发超限阻断
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            if socket.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let first = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00";
            let _ = socket
                .write_all(format!("{:x}\r\n", first.len()).as_bytes())
                .await;
            let _ = socket.write_all(first).await;
            let _ = socket.write_all(b"\r\n").await;
            let big = vec![0x55u8; 8192];
            let _ = socket
                .write_all(format!("{:x}\r\n", big.len()).as_bytes())
                .await;
            let _ = socket.write_all(&big).await;
            let _ = socket.write_all(b"\r\n0\r\n\r\n").await;
        });

        let temp_dir = std::env::temp_dir().join(format!(
            "studio-ssrf-media-toolarge-{}",
            uuid::Uuid::new_v4()
        ));
        let dest = temp_dir.join("too-big.mp4");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .get(format!("http://{addr}/too-big.mp4"))
            .send()
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let err = stream_response_to_file(response, &dest, 1024, deadline)
            .await
            .unwrap_err();
        let _ = server.await;

        assert!(
            matches!(err, DownloadError::TooLarge { limit: 1024 }),
            "超过 max_bytes 必须返回 TooLarge，实际：{err:?}"
        );
        assert!(!dest.exists(), "超限中止后目标文件不得存在");
        if temp_dir.exists() {
            let leftovers: Vec<String> = fs::read_dir(&temp_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                leftovers.is_empty(),
                "超限中止后必须彻底清理临时文件，残留：{leftovers:?}"
            );
            let _ = fs::remove_dir_all(&temp_dir);
        }
    }
}
