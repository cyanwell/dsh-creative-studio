//! 渠道可用模型的自动发现与缓存（照 dsh-image-gen 的 src/channel-model-discovery.ts）。
//!
//! 工作台过去只给配置里写死的模型 id —— 那是猜的。中转站的目录随时变，官方行只写默认模型，
//! 于是厂商实际在服务、操作者没敲过的模型永远不可达：在选择器里看不见，硬发还会被拒。
//!
//! 这个模块去问端点它服务什么。**最要紧的一条规则是：发现永不阻塞一次渲染。**
//!
//!   * widen_models / with_cached_channel_models 是同步的，只读缓存。界面刷新走它们，
//!     所以卡片和选择器的出字速度和这个功能出现之前一样。
//!   * prime_channel_models / discover_official_models 是唯一的网络路径，填缓存用。
//!     它们是 async 而不是自己 spawn：**要不要 fire-and-forget 由调用方决定**
//!     （TS 里用 void promise.catch()，本工作台里由宿主决定 tokio::spawn 还是 await）。
//!
//! 缓存是冷的，就先按配置里的 id 画一帧，探测落地后自动变宽。合并顺序保住人的意图：
//! 配置里写的在前（保序），发现的追加在后。
//!
//! 与 TS 的三处有意差异（不是漏移植）：
//!
//! 1. TS 的缓存键是 baseURL + 凭据引用名；本工作台每个 provider 只有一份 keyring 凭据
//!    （配置里也不存密钥引用），所以键里不需要凭据那一半。
//! 2. TS 有 openaiCompatChannels（一个数组，多个中转站行）与 StudioProviderProfile；
//!    本工作台的 ImageGenConfig 只有**一行**扁平的中转站字段，profile 结构在 lib.rs/SQLite。
//!    所以这里不返回「被加宽的 Config」，而是返回「加宽后的 id 列表 + 要不要探测」，
//!    由调用方决定落到哪一行上。
//! 3. TS 的 in-flight 去重是「把同一个 Promise 交给第二个调用者」，第二个调用者等它完成。
//!    本工作台没有 tokio 的 sync feature（不能改 Cargo.toml），做不到共享同一个 future，
//!    所以用「探测中标记」：第二个调用者**不重拨**，立刻拿到当前缓存（可能是旧值或空）。
//!    对渲染路径（fire-and-forget）来说效果相同；对「我要等这次结果」的调用者，
//!    它自己就是第一个调用者，拿到的就是本次结果。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use studio_api::Provider;

use crate::image_gen_config::ImageGenConfig;
use crate::test_route;

/// 一次端点答复在缓存里活多久（channel-model-discovery.ts:52），成功与失败同样对待。
pub const CHANNEL_MODEL_DISCOVERY_TTL: Duration = Duration::from_secs(5 * 60);

/// 一次后台探测最多等多久（channel-model-discovery.ts:55）。
/// 比设置卡片的 10s 短：这是渲染旁边的副任务，慢了就该让位。
pub const CHANNEL_MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(4);

/// 探测标记最多挂多久。超过它说明上一次探测的 future 被丢掉了（调用方取消），
/// 标记必须自己过期 —— 否则那个端点会从此「永远在探测中」，再也收不到新目录。
const PROBE_ABANDONED_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
struct CacheEntry {
    expires_at: Instant,
    models: Vec<String>,
}

#[derive(Default)]
struct DiscoveryState {
    cache: HashMap<String, CacheEntry>,
    /// key -> 开始探测的时刻。
    inflight: HashMap<String, Instant>,
}

static STATE: OnceLock<Mutex<DiscoveryState>> = OnceLock::new();

/// 取全局缓存锁。
///
/// 锁中毒时继续用：这里存的全是「可以重新探测一次的派生数据」，
/// 为了一个曾经 panic 的线程把整个发现功能永久关掉，代价远大于多探一次。
fn state() -> MutexGuard<'static, DiscoveryState> {
    STATE
        .get_or_init(|| Mutex::new(DiscoveryState::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ───────────────────────── 缓存键 ─────────────────────────

/// 中转站那一行的键。前缀是必需的：官方行的键里含 provider slug，
/// 万一某个 relay 的 baseURL 长得像那串，两套键会撞到一起。
fn relay_key(base_url: &str) -> String {
    format!("relay\u{0}{}", base_url.trim())
}

/// 官方行的键：provider + 目录地址。
///
/// 地址参与组键，所以「换个 endpoint」自然就是另一个键 —— 不需要额外的失效逻辑。
fn official_key(provider: Provider, endpoint: &str) -> String {
    format!("official\u{1}{}\u{1}{endpoint}", provider.slug())
}

// ───────────────────────── 缓存读写 ─────────────────────────

/// 记一次探测的结果。
///
/// ★ 这里有一个刻意的区别（channel-model-discovery.ts:320-328 的注释是同一件事）：
///   - None  = 端点**没有**给出有用的答复（连不上 / 超时 / 401 / body 不是 JSON）。
///     此时保留上一次的好目录，只把 TTL 往后推一格：突发故障不该让用户选中的模型
///     从选择器里消失，而坏掉的端点也该五分钟后再试，而不是每次渲染都试。
///   - Some(空数组) = 端点**答了**，它就是没有模型。这是真话，必须覆盖。
///
///   把两者合并成一个「空」是最容易写出来的版本，也是最坏的一种：
///   一次 500 之后目录被清空，用户会以为中转站把模型下架了。
fn remember(key: &str, models: Option<Vec<String>>, now: Instant) {
    let mut state = state();
    let previous = state.cache.get(key).map(|entry| entry.models.clone());
    let models = models.or(previous).unwrap_or_default();
    state.cache.insert(
        key.to_owned(),
        CacheEntry {
            expires_at: now + CHANNEL_MODEL_DISCOVERY_TTL,
            models,
        },
    );
}

/// 已知的 id，**不看年龄**。过期的也照样给：让选中的模型先留在选择器里，刷新在跑。
fn aged_models(key: &str) -> Option<Vec<String>> {
    state().cache.get(key).map(|entry| entry.models.clone())
}

/// 还在 TTL 内（不欠一次刷新）。
fn is_fresh(key: &str, now: Instant) -> bool {
    state()
        .cache
        .get(key)
        .is_some_and(|entry| entry.expires_at > now)
}

/// 认领一次探测。true = 你去探；false = 已经有人在探，别重拨。
fn begin_probe(key: &str) -> bool {
    begin_probe_at(key, Instant::now())
}

/// 带时刻的版本：让测试能不睡觉就验证「标记会自己过期」。
fn begin_probe_at(key: &str, now: Instant) -> bool {
    let mut state = state();
    match state.inflight.get(key) {
        Some(started) if now.duration_since(*started) < PROBE_ABANDONED_AFTER => false,
        _ => {
            state.inflight.insert(key.to_owned(), now);
            true
        }
    }
}

fn end_probe(key: &str) {
    state().inflight.remove(key);
}

/// 丢掉全部缓存（换配置、跑测试、用户点「重新发现」时用）。
pub fn forget_discovered_models() {
    let mut state = state();
    state.cache.clear();
    state.inflight.clear();
}

/// 只丢某个中转站那一行。
pub fn forget_channel_models(base_url: &str) {
    let key = relay_key(base_url);
    let mut state = state();
    state.cache.remove(&key);
    state.inflight.remove(&key);
}

/// 只丢某一家官方的全部端点。
pub fn forget_official_models(provider: Provider) {
    let prefix = format!("official\u{1}{}\u{1}", provider.slug());
    let mut state = state();
    state.cache.retain(|key, _| !key.starts_with(&prefix));
}

// ───────────────────────── 合并 ─────────────────────────

/// 配置在前、发现在后，去空、去重、去首尾空白。
///
/// 顺序不是小事：前几位是用户亲手写的，他点开选择器第一眼要看见自己的选择，
/// 不能被端点返回的顺序挤到后面去。
fn merged_models(configured: &[String], discovered: &[String]) -> Vec<String> {
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    for raw in configured.iter().chain(discovered.iter()) {
        let id = raw.trim();
        if id.is_empty() || !seen.insert(id.to_owned()) {
            continue;
        }
        merged.push(id.to_owned());
    }
    merged
}

// ───────────────────────── 渲染路径（同步、只读）─────────────────────────

/// 同步读一次的结果：能给的 id，以及「要不要顺手去探一次」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelsView {
    pub models: Vec<String>,
    /// true = 该行没被问过，或者问过但已过期。调用方可以选择 start 一次探测。
    pub refresh: bool,
}

/// 某一行的缓存键；算不出来（没有地址等）就是 None —— 这种行不该被探测。
fn row_key(provider: Provider, config: &ImageGenConfig) -> Option<String> {
    key_for_base(provider, test_route::configured_base(provider, config))
}

/// 按一个显式 baseURL 算缓存键。
///
/// profile 行自带 base_url（存在 SQLite 里），可能与全局 ImageGenConfig 不同 ——
/// 用全局地址去组键，就会把「这一行探过没有」判错，甚至借到别行的缓存。
fn key_for_base(provider: Provider, base_url: &str) -> Option<String> {
    if provider == Provider::OpenAiCompat {
        let base = base_url.trim();
        if base.is_empty() {
            return None;
        }
        return Some(relay_key(base));
    }
    let endpoint = test_route::models_endpoint_for_base(provider, base_url).ok()?;
    Some(official_key(provider, &endpoint))
}

/// 加宽一行：把已知道的 id 接在配置的 id 后面，并说明要不要刷新。
///
/// **这是渲染路径，也是校验路径** —— 没有 await、没有网络，所以选择器里看得见的
/// 和发出去能通过的必然是同一份清单（两边读同一个缓存）。
///
/// 缓存从未建立时原样返回并要一次刷新；缓存过期时**仍然**把过期的那份接上，
/// 让用户选的模型在刷新跑完之前不会从选择器里消失。
pub fn widen_models(
    provider: Provider,
    config: &ImageGenConfig,
    configured: &[String],
    has_key: bool,
    now: Instant,
) -> ModelsView {
    widen_models_for_base(
        provider,
        test_route::configured_base(provider, config),
        configured,
        has_key,
        now,
    )
}

/// 按一行**自己的** baseURL 加宽。
///
/// 存在的理由：本工作台的 profile 每行存着自己的 base_url，而全局 ImageGenConfig 另有一份。
/// 两者可能不同（换全局配置不该顺手改掉某份 profile 的地址），所以加宽 profile 行时
/// 必须用行自己的地址 —— 用全局地址会把「这行探过没有」判错。
pub fn widen_models_for_base(
    provider: Provider,
    base_url: &str,
    configured: &[String],
    has_key: bool,
    now: Instant,
) -> ModelsView {
    let unchanged = ModelsView {
        models: configured.to_vec(),
        refresh: false,
    };
    // 没有密钥就没有可探测的东西；但这是「本地事实」，不是这一行「已探明」，
    // 所以 refresh 必须是 false（不欠探测），否则调用方会每帧发起一次注定失败的请求。
    if !has_key {
        return unchanged;
    }
    let Some(key) = key_for_base(provider, base_url) else {
        return unchanged;
    };
    let Some(known) = aged_models(&key) else {
        return ModelsView {
            models: configured.to_vec(),
            refresh: true,
        };
    };
    ModelsView {
        models: merged_models(configured, &known),
        refresh: !is_fresh(&key, now),
    }
}

/// 中转站那一行的便捷入口（照 TS 的 withCachedChannelModels）：
/// 配置里的 openaiCompatModel 在前，发现的在后。
pub fn with_cached_channel_models(config: &ImageGenConfig, now: Instant) -> ModelsView {
    let configured: Vec<String> = [config.openai_compat_model.clone()]
        .into_iter()
        .filter(|id| !id.trim().is_empty())
        .collect();
    // 这一行有没有密钥，本模块不知道（它不读 keyring）。所以这里只读缓存：
    // 缓存里有就说有，没有就说没有 —— 加宽本身不需要密钥。
    let key = row_key(Provider::OpenAiCompat, config);
    let Some(key) = key else {
        return ModelsView {
            models: configured,
            refresh: false,
        };
    };
    let Some(known) = aged_models(&key) else {
        return ModelsView {
            models: configured,
            refresh: true,
        };
    };
    ModelsView {
        models: merged_models(&configured, &known),
        refresh: !is_fresh(&key, now),
    }
}

// ───────────────────────── 探测路径（异步、填缓存）─────────────────────────

/// 问中转站那一行它服务什么图像模型，并缓存答复。
///
/// 失败按成功一样的 TTL 缓存（remember(None) 保留旧值并续期）：
/// 每次渲染都告诉用户「中转站离线」比只显示配置里的 id 更糟。
/// baseURL 空着的那一行既不探测也不缓存 —— 用户之后把地址填上，下一帧就生效。
/// 给「还没保存的草稿」拉一次模型列表 —— 服务端路由用的入口。
///
/// 与 `prime_channel_models` 的区别：那个写缓存（键是 base_url），这个**不写**。
/// 理由：草稿的地址随时会被改，把草稿的结果灌进缓存，等于用一次试验污染了后续所有渲染。
///
/// `base_url` 为空时返回空列表，由调用方给用户一句「先填地址」。
pub async fn discover_for_draft(
    base_url: &str,
    provider: Option<crate::Provider>,
    api_key: Option<&str>,
) -> Vec<String> {
    let base = base_url.trim();
    if base.is_empty() && provider.is_none() {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    else {
        return Vec::new();
    };
    // 造一份只用于这次请求的配置：不改全局，不落缓存。
    let mut config = crate::image_gen_config::ImageGenConfig::default();
    if !base.is_empty() {
        config.openai_compat_base_url = base.to_owned();
    }
    match provider {
        Some(provider) => discover_official_models(&client, provider, &config, api_key).await,
        None => {
            // ★ 直接调底层取数，不走 prime_channel_models。
            //   那个函数会 remember() 写缓存 —— 而草稿的地址和密钥随时会改，
            //   一次失败的试验会把错结论留在缓存里，影响之后所有渲染。
            let Some(api_key) = api_key.filter(|k| !k.trim().is_empty()) else {
                return Vec::new();
            };
            test_route::fetch_openai_image_models(
                &client,
                Provider::OpenAiCompat,
                &config,
                Some(api_key),
                CHANNEL_MODEL_DISCOVERY_TIMEOUT,
            )
            .await
            .unwrap_or_default()
        }
    }
}

pub async fn prime_channel_models(
    client: &reqwest::Client,
    config: &ImageGenConfig,
    api_key: Option<&str>,
) -> Vec<String> {
    let base = config.openai_compat_base_url.trim();
    if base.is_empty() {
        return Vec::new();
    }
    let key = relay_key(base);
    if is_fresh(&key, Instant::now()) {
        return aged_models(&key).unwrap_or_default();
    }
    // 「没有密钥」是本地事实，不是端点的回答：拿它去填缓存，就等于让用户补填密钥之后
    // 还要空等一个 TTL。所以直接返回，什么都不记。
    let Some(api_key) = api_key else {
        return Vec::new();
    };
    if !begin_probe(&key) {
        return aged_models(&key).unwrap_or_default();
    }
    let pulled = match test_route::fetch_openai_image_models(
        client,
        Provider::OpenAiCompat,
        config,
        Some(api_key),
        CHANNEL_MODEL_DISCOVERY_TIMEOUT,
    )
    .await
    {
        Ok(models) => Some(models),
        // 连不上 / 401 / 不是 JSON：都算「端点没答」，保留上一次的好目录。
        Err(_) => None,
    };
    remember(&key, pulled, Instant::now());
    end_probe(&key);
    aged_models(&key).unwrap_or_default()
}

/// 问某一家官方行它服务什么图像模型，并缓存答复。
///
/// 每一家的答复形状都不同（Google 分页目录、DashScope 按 IG 能力打标、
/// Ark 只认 Seedream/SeedEdit、其余共用 OpenAI /models），所以这里**复用
/// test_route 的 fetch_***，而不是再写一套解析：两份解析迟早在「什么算图像模型」
/// 上给出不同答案，然后选择器会提供一个生成接口拒收的 id。
///
/// 任何失败都返回空列表、不污染缓存。
pub async fn discover_official_models(
    client: &reqwest::Client,
    provider: Provider,
    config: &ImageGenConfig,
    api_key: Option<&str>,
) -> Vec<String> {
    let Some(api_key) = api_key else {
        return Vec::new();
    };
    let Ok(endpoint) = test_route::models_endpoint(provider, config) else {
        return Vec::new();
    };
    let key = official_key(provider, &endpoint);
    if is_fresh(&key, Instant::now()) {
        return aged_models(&key).unwrap_or_default();
    }
    if !begin_probe(&key) {
        return aged_models(&key).unwrap_or_default();
    }
    let pulled = match test_route::fetch_provider_models(
        client,
        provider,
        config,
        Some(api_key),
        CHANNEL_MODEL_DISCOVERY_TIMEOUT,
    )
    .await
    {
        Ok(models) => Some(models),
        // 只有解析成功的目录才覆盖缓存；传输错误或不可解析的 body 保留上一次的好清单。
        Err(_) => None,
    };
    remember(&key, pulled, Instant::now());
    end_probe(&key);
    aged_models(&key).unwrap_or_default()
}

/// 按 provider 选探测路径：中转站走 relay 那一行，其余六家走官方目录。
///
/// 调用方拿到它就可以 fire-and-forget（宿主 tokio::spawn 或直接 await），
/// 本模块不替调用方决定生命周期。
pub async fn refresh_provider_models(
    client: &reqwest::Client,
    provider: Provider,
    config: &ImageGenConfig,
    api_key: Option<&str>,
) -> Vec<String> {
    if provider == Provider::OpenAiCompat {
        prime_channel_models(client, config, api_key).await
    } else {
        discover_official_models(client, provider, config, api_key).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_gen_config::ImageGenConfig;

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// 一个只答一次的最小 HTTP 服务器（理由见 test_route.rs 的同名函数）：
    /// 只答一次就能顺带证明第二次调用没有走网络。
    async fn serve_once(body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0u8; 4096];
                let _ = socket.read(&mut buffer).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn the_ttl_and_the_probe_timeout_are_the_numbers_from_the_ts() {
        assert_eq!(CHANNEL_MODEL_DISCOVERY_TTL, Duration::from_secs(5 * 60));
        assert_eq!(CHANNEL_MODEL_DISCOVERY_TIMEOUT, Duration::from_secs(4));
    }

    #[test]
    fn an_unanswered_probe_keeps_the_last_good_catalog_and_renews_the_ttl() {
        let base = "https://unanswered.example.com/v1";
        let key = relay_key(base);
        let started = Instant::now();
        remember(&key, Some(ids(&["flux-schnell"])), started);
        // 四百秒后端点「没答」（None）—— 这是 500、超时、连不上的共同形态。
        let later = started + Duration::from_secs(400);
        remember(&key, None, later);
        assert_eq!(
            aged_models(&key),
            Some(ids(&["flux-schnell"])),
            "一次故障不该让用户选中的模型从选择器里消失"
        );
        assert!(
            is_fresh(&key, later),
            "没答也要续一个 TTL，否则下一次渲染会立刻重拨"
        );
        forget_channel_models(base);
    }

    #[test]
    fn an_empty_answer_really_replaces_the_catalog() {
        let base = "https://answered-empty.example.com/v1";
        let key = relay_key(base);
        let started = Instant::now();
        remember(&key, Some(ids(&["flux-schnell"])), started);
        // 端点明确答了「我一个图像模型都没有」—— 这是真话，必须覆盖。
        remember(&key, Some(Vec::new()), started);
        assert_eq!(aged_models(&key), Some(Vec::new()));
        forget_channel_models(base);
    }

    #[test]
    fn merged_models_keep_configured_order_and_drop_blanks_and_duplicates() {
        let merged = merged_models(
            &ids(&["configured-first", "  padded  ", "", "both"]),
            &ids(&["discovered-first", "both", "configured-first"]),
        );
        assert_eq!(
            merged,
            ids(&["configured-first", "padded", "both", "discovered-first"])
        );
    }

    #[test]
    fn a_cold_relay_row_paints_configured_models_and_owes_a_probe() {
        let mut config = ImageGenConfig::default();
        config.openai_compat_base_url = "https://cold.example.com/v1".to_owned();
        config.openai_compat_model = "configured-relay".to_owned();
        let view = with_cached_channel_models(&config, Instant::now());
        assert_eq!(view.models, ids(&["configured-relay"]));
        assert!(view.refresh, "没问过的行欠一次探测");
    }

    #[test]
    fn a_warm_relay_row_widens_config_first_discovery_last() {
        let base = "https://warm.example.com/v1";
        let mut config = ImageGenConfig::default();
        config.openai_compat_base_url = base.to_owned();
        config.openai_compat_model = "configured-relay".to_owned();
        let key = relay_key(base);
        remember(&key, Some(ids(&["flux-schnell", "configured-relay"])), Instant::now());
        let view = with_cached_channel_models(&config, Instant::now());
        assert_eq!(view.models, ids(&["configured-relay", "flux-schnell"]));
        assert!(!view.refresh, "TTL 内不该再探");
        forget_channel_models(base);
    }

    #[test]
    fn an_aged_row_still_serves_its_ids_and_owes_a_refresh() {
        let base = "https://aged.example.com/v1";
        let mut config = ImageGenConfig::default();
        config.openai_compat_base_url = base.to_owned();
        config.openai_compat_model = "configured-relay".to_owned();
        let started = Instant::now();
        let key = relay_key(base);
        remember(&key, Some(ids(&["flux-schnell"])), started);
        // 十分钟后：过期了，但 id 还要给 —— 刷新在跑的那几帧不能让选择器塌掉。
        let later = started + Duration::from_secs(600);
        let view = with_cached_channel_models(&config, later);
        assert_eq!(view.models, ids(&["configured-relay", "flux-schnell"]));
        assert!(view.refresh);
        forget_channel_models(base);
    }

    #[test]
    fn a_reserved_probe_marker_keeps_the_second_caller_off_the_wire() {
        let base = "https://inflight.example.com/v1";
        let key = relay_key(base);
        let started = Instant::now();
        assert!(begin_probe_at(&key, started), "第一个调用者拿标记");
        assert!(
            !begin_probe_at(&key, started + Duration::from_millis(10)),
            "同时的第二个调用者不该重拨"
        );
        end_probe(&key);
        assert!(
            begin_probe_at(&key, started + Duration::from_millis(20)),
            "探测结束后要能重新认领"
        );
        end_probe(&key);
    }

    #[test]
    fn an_abandoned_probe_marker_expires_instead_of_blocking_forever() {
        let base = "https://abandoned.example.com/v1";
        let key = relay_key(base);
        let started = Instant::now();
        assert!(begin_probe_at(&key, started));
        assert!(
            begin_probe_at(&key, started + PROBE_ABANDONED_AFTER),
            "上一次 future 被调用方丢掉时，标记必须自己过期，否则这个端点永远收不到新目录"
        );
        end_probe(&key);
    }

    #[test]
    fn a_provider_row_without_an_address_cannot_be_keyed() {
        let config = ImageGenConfig::default();
        assert_eq!(
            row_key(Provider::OpenAiCompat, &config),
            None,
            "中转站没填地址就没有可探测的行"
        );
        assert!(row_key(Provider::Google, &config).is_some());
    }

    #[tokio::test]
    async fn a_missing_key_never_reaches_the_cache() {
        let mut config = ImageGenConfig::default();
        config.zhipu_base_url = "https://no-key.example.com/api/paas/v4".to_owned();
        let client = test_route::probe_client(false).expect("client");
        let models = discover_official_models(&client, Provider::Zhipu, &config, None).await;
        assert!(models.is_empty());
        // 补填密钥之后必须立刻能探，不能空等一个 TTL。
        let view = widen_models(
            Provider::Zhipu,
            &config,
            &ids(&["glm-image"]),
            true,
            Instant::now(),
        );
        assert!(view.refresh, "「没有密钥」是本地事实，不该被记成「已探明」");
        assert_eq!(view.models, ids(&["glm-image"]));
    }

    #[tokio::test]
    async fn an_empty_relay_address_is_neither_probed_nor_cached() {
        let config = ImageGenConfig::default();
        let client = test_route::probe_client(false).expect("client");
        assert!(
            prime_channel_models(&client, &config, Some("relay-key"))
                .await
                .is_empty()
        );
        let view = with_cached_channel_models(&config, Instant::now());
        assert!(!view.refresh, "没有地址的行不该欠一次探测");
    }

    #[tokio::test]
    async fn a_loopback_catalog_is_fetched_then_served_from_the_cache() {
        let base = serve_once("{\"data\":[{\"id\":\"glm-image-2\"},{\"id\":\"glm-4\"}]}").await;
        let mut config = ImageGenConfig::default();
        config.zhipu_base_url = format!("{base}/api/paas/v4");
        let client = test_route::probe_client(false).expect("client");
        let first = discover_official_models(&client, Provider::Zhipu, &config, Some("test-key")).await;
        assert_eq!(first, ids(&["glm-image-2"]), "智谱只认 glm-image / cogview");
        // 服务器只答一次，此刻已经关了：还能拿到同样的清单，说明走的是缓存。
        let second = discover_official_models(&client, Provider::Zhipu, &config, Some("test-key")).await;
        assert_eq!(second, first);
        let view = widen_models(
            Provider::Zhipu,
            &config,
            &ids(&["glm-image"]),
            true,
            Instant::now(),
        );
        assert_eq!(view.models, ids(&["glm-image", "glm-image-2"]));
        assert!(!view.refresh);
        forget_official_models(Provider::Zhipu);
    }

    #[test]
    fn a_profile_row_is_keyed_by_its_own_address_not_the_global_config() {
        // profile 存在 SQLite 里、自带 base_url；全局 ImageGenConfig 那一行是空的。
        // 用全局地址去组键，就会把这一行判成「没地址、不欠探测」，永远探不到东西。
        let global = ImageGenConfig::default();
        let profile_base = "https://profile-only.example.com/v1";
        let configured = ids(&["configured-relay"]);
        let key = relay_key(profile_base);
        remember(&key, Some(ids(&["flux-schnell"])), Instant::now());

        let row = widen_models_for_base(
            Provider::OpenAiCompat,
            profile_base,
            &configured,
            true,
            Instant::now(),
        );
        assert_eq!(row.models, ids(&["configured-relay", "flux-schnell"]));
        assert!(!row.refresh);

        let global_view = widen_models(
            Provider::OpenAiCompat,
            &global,
            &configured,
            true,
            Instant::now(),
        );
        assert_eq!(
            global_view.models,
            configured,
            "全局那一行没有地址，不能借到 profile 行的缓存"
        );
        assert!(!global_view.refresh);
        forget_channel_models(profile_base);
    }
}
