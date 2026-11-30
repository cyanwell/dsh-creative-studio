//! 连通性探测与模型列表拉取（照 dsh-image-gen 的 src/test-route.ts）。
//!
//! 这个模块解决的是「配置里写的模型 id 是猜的」：中转站的目录随时会变，官方行只写
//! 默认模型，厂商实际在服务、操作者没敲过的模型就永远不可达。所以去问端点它到底服务什么。
//!
//! 和 TS 的两处有意差异（不是漏移植，写在这里免得下一个人以为是 bug）：
//!
//! 1. TS 的 serveTestConnection 是一个 http 路由处理器（同源校验 / 方法 / content-type /
//!    body 上限 / JSON 回包）。本工作台的路由在 lib.rs 的 HTTP 层，不在这个模块能碰的范围，
//!    所以这里只移植判断与取数（probe_target / fetch_* / parse_* / filter_*），
//!    路由外壳留给调用方。没有这个外壳，模块现在还不能直接被 HTTP 调。
//! 2. TS 的订阅通道（chatgpt-sub / grok-sub / google-sub）不移植：它们没有可探测的
//!    HTTP 目录，靠 SubscriptionManager 的登录态判断，而本工作台的 Provider 枚举只有 7 家、
//!    也没有订阅通道。等真要做订阅时再按 login_status 的语义补，不要在这里造假分支。
//!
//! 没有 regex 依赖（不能改 Cargo.toml），TS 里六个正则全部手写成字符串匹配 ——
//! 逐条对应，语义等价性在测试里逐个钉住（见本文件 tests）。

use std::time::Duration;

use serde_json::Value;
use studio_api::Provider;

use crate::image_gen_config::{
    DEFAULT_COMFYUI_BASE_URL, DEFAULT_DASHSCOPE_ENDPOINT, DEFAULT_GOOGLE_ENDPOINT,
    DEFAULT_OPENAI_BASE_URL, DEFAULT_SEEDREAM_BASE_URL, DEFAULT_XAI_BASE_URL,
    DEFAULT_ZHIPU_BASE_URL, ImageGenConfig,
};
use crate::redact::redact_secrets;

/// 设置卡片点一次「测试」等多久（test-route.ts:23）。发现路径自己用 4s，不走这个。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Google 目录一页装得下（test-route.ts:180）。
const GOOGLE_MODELS_PAGE_SIZE: u32 = 1000;

/// 错误正文最多回传多少字符（test-route.ts:208 的 slice(0, 300)）。
const ERROR_BODY_CHARS: usize = 300;

/// 回传 body 最多读多少字节。TS 把整个 body 读进内存再截 300 字；
/// 这里先卡字节数 —— 一个坏掉的中转站能回 10MB HTML，没必要先吃掉再扔。
const ERROR_BODY_BYTES: usize = 4096;

/// 成功响应最多解析多大。目录页正常只有几 KB，2 MiB 是「明显不对劲」的线。
/// 未确认：这个上限是估的，没有实测过任何一家会超过多少。
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;

// ───────────────────────── 错误与结果类型 ─────────────────────────

/// 构造探测目标失败的两个原因：地址没配、地址不成形。
///
/// 「没配」和「配错」必须分开：前者是用户还没填（能引导他去填），
/// 后者是他填了但写坏了（要告诉他哪个字段坏了）。合成一个错误就没法给这两种提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    /// 中转站那一行没填 baseURL —— TS 的 Base URL is not configured。
    MissingBaseUrl,
    /// 地址解析不了（不是绝对 URL、含非法字符等）。
    InvalidUrl(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBaseUrl => write!(f, "Base URL is not configured"),
            Self::InvalidUrl(detail) => write!(f, "端点地址无效：{detail}"),
        }
    }
}

impl std::error::Error for ProbeError {}

/// 一次探测要打哪儿、带什么头。
///
/// 头用有序的 (名, 值) 而不是 HeaderMap：顺序稳定，测试里能逐字比，
/// 也不会因为 HeaderMap 的大小写归一化把 x-goog-api-key 的原始写法藏起来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// 一次探测失败的三种原因（test-route.ts:91 的三个 reason）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeReason {
    /// 没有可用密钥 —— 这是本地事实，不是端点的回答。调用方不该把它当成「端点不可用」。
    MissingKey,
    /// 401 / 403：端点答了，但钥匙不对。
    Unauthorized,
    /// 其它一切（连不上、5xx、返回的不是 JSON、地址没配…）。
    Error,
}

impl ProbeReason {
    /// 给界面/回执用的稳定标识，照 TS 的字面值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingKey => "missing-key",
            Self::Unauthorized => "unauthorized",
            Self::Error => "error",
        }
    }
}

/// 失败携带的细节：reason 决定界面怎么说，message 只在 Error 时有内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFailure {
    pub reason: ProbeReason,
    pub message: Option<String>,
}

impl ProbeFailure {
    fn missing_key() -> Self {
        Self {
            reason: ProbeReason::MissingKey,
            message: None,
        }
    }

    fn unauthorized() -> Self {
        Self {
            reason: ProbeReason::Unauthorized,
            message: None,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            reason: ProbeReason::Error,
            message: Some(message.into()),
        }
    }

    fn from_probe_error(error: ProbeError) -> Self {
        Self::error(error.to_string())
    }
}

impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.message {
            Some(message) => write!(f, "{}: {message}", self.reason.as_str()),
            None => write!(f, "{}", self.reason.as_str()),
        }
    }
}

/// 连通性探测的结果（test-route.ts:89 的 ProbeResult）。
/// TS 是两个成员的结构体联合，这里用 Result —— 成功不带负载，所以就是 ()。
pub type ProbeResult = Result<(), ProbeFailure>;

/// 模型拉取的结果（test-route.ts:94 的 ModelsResult）：成功的负载是过滤后的 id 列表。
pub type ModelsResult = Result<Vec<String>, ProbeFailure>;

// ───────────────────────── 探测目标 ─────────────────────────

/// 每家图生图的目录地址（不是生成地址）。
///
/// 与 probe_target 分开的原因：发现路径要拿它当缓存键（channel-model-discovery.ts:189
/// 也是只取 .url 来组键），而组键时手上不一定有密钥 —— 官方行在「没填 key」时也要
/// 能算出这个地址，否则「填了 key 之后要不要重新探测」就判不出来了。
pub fn models_endpoint(provider: Provider, config: &ImageGenConfig) -> Result<String, ProbeError> {
    models_endpoint_for_base(provider, configured_base(provider, config))
}

/// 全局配置里「这一家的地址」是哪个字段。
///
/// 单独拿出来是因为 profile 行有自己的 base_url（SQLite 里存的），不一定等于这里；
/// 有了它，两条路径就能共用同一个地址→目录的规则，而不用各写一套。
pub fn configured_base<'a>(provider: Provider, config: &'a ImageGenConfig) -> &'a str {
    match provider {
        Provider::Google => config.google_endpoint.as_str(),
        Provider::OpenAi => config.openai_base_url.as_str(),
        Provider::OpenAiCompat => config.openai_compat_base_url.as_str(),
        Provider::Seedream => config.seedream_base_url.as_str(),
        Provider::DashScope => config.dashscope_endpoint.as_str(),
        Provider::Xai => config.xai_base_url.as_str(),
        Provider::Zhipu => config.zhipu_base_url.as_str(),
    }
}

/// 按一个**显式给出的** baseURL 算目录地址。
///
/// 存在的理由：本工作台的 profile 存在 SQLite 里，每行自带 base_url，
/// 它可能与全局 ImageGenConfig 不同（换工作台配置不该顺手改掉某份 profile 的地址）。
/// 所以加宽 profile 那一行时必须用行自己的地址，不能借用全局配置。
pub fn models_endpoint_for_base(
    provider: Provider,
    base_url: &str,
) -> Result<String, ProbeError> {
    let trimmed = base_url.trim();
    match provider {
        // Google 不能直接拼 /models：用户填的可能是 .../v1beta，也可能是整条
        // .../v1beta/interactions，两种都要还原成 .../v1beta/models。
        Provider::Google => google_models_endpoint(trimmed),
        // DashScope 的目录在 /api/v1/models，和它生成用的 /services/... 不同根。
        Provider::DashScope => join_url(or_default(trimmed, DEFAULT_DASHSCOPE_ENDPOINT), "models"),
        Provider::Seedream => join_url(or_default(trimmed, DEFAULT_SEEDREAM_BASE_URL), "models"),
        Provider::OpenAi => join_url(or_default(trimmed, DEFAULT_OPENAI_BASE_URL), "models"),
        // xAI 有专用的图像模型列表端点，不走 /models（test-route.ts:250）。
        Provider::Xai => join_url(or_default(trimmed, DEFAULT_XAI_BASE_URL), "image-generation-models"),
        Provider::Zhipu => join_url(or_default(trimmed, DEFAULT_ZHIPU_BASE_URL), "models"),
        // 中转站没有默认地址，绝不回落到 api.openai.com：
        // 用中转站的钥匙去打官方端点，只会拿到一个误导性的 401，
        // 然后用户会去查自己的 key 有没有填错 —— 这是最坏的一种「帮倒忙」。
        Provider::OpenAiCompat => {
            if trimmed.is_empty() {
                return Err(ProbeError::MissingBaseUrl);
            }
            join_url(trimmed, "models")
        }
    }
}

/// 一次探测的完整目标：目录地址 + 鉴权头。
///
/// 密钥由调用方传进来（本模块不读 keyring、不碰凭证存储）：
/// 这样它既能被 StudioCore 用真实凭据驱动，也能在测试里用假密钥跑通整条链。
pub fn probe_target(
    provider: Provider,
    config: &ImageGenConfig,
    api_key: &str,
) -> Result<ProbeTarget, ProbeError> {
    let url = models_endpoint(provider, config)?;
    Ok(ProbeTarget {
        url,
        headers: auth_headers(provider, api_key),
    })
}

/// Google 认 x-goog-api-key（没有 Bearer），其余六家都是 Bearer。
///
/// 这条不能「统一成 Bearer 省事」：Google 收到 Bearer 会直接 401，
/// 而界面上是「密钥不对」—— 又变成让用户怀疑自己的 key。
fn auth_headers(provider: Provider, api_key: &str) -> Vec<(String, String)> {
    if provider == Provider::Google {
        vec![("x-goog-api-key".to_owned(), api_key.to_owned())]
    } else {
        vec![("authorization".to_owned(), format!("Bearer {api_key}"))]
    }
}

/// ComfyUI 的健康端点：system_stats，不带任何密钥（本机服务）。
///
/// ComfyUI 不是 Provider 的成员（它没有云端目录，只列本机 workflow），
/// 所以单开一个函数，而不是往枚举里塞第八个值 —— 那会让所有 match 都多一条假分支。
pub fn comfyui_probe_target(config: &ImageGenConfig) -> Result<ProbeTarget, ProbeError> {
    Ok(ProbeTarget {
        url: join_url(
            or_default(&config.comfyui_base_url, DEFAULT_COMFYUI_BASE_URL),
            "system_stats",
        )?,
        headers: Vec::new(),
    })
}

/// .../v1beta 与 .../v1beta/interactions 都还原成 .../v1beta/models。
///
/// 与 TS 的一处有意差异：TS（google.ts:135-143）是「把路径最后一段替换成 models」，
/// 所以 .../v1beta 会被它改成 .../models（丢了一级版本路径）。本工作台的
/// image_adapters.rs:330 已经把「填短了」当成合法形态，这里跟随它：
/// 短形态补 /models，长形态把 /interactions 换成 /models。
/// 两个真实形态结果一致，短形态不再产出坏地址。
fn google_models_endpoint(endpoint: &str) -> Result<String, ProbeError> {
    let trimmed = endpoint.trim();
    let base = if trimmed.is_empty() {
        DEFAULT_GOOGLE_ENDPOINT
    } else {
        trimmed
    };
    let mut url = reqwest::Url::parse(base).map_err(|error| ProbeError::InvalidUrl(error.to_string()))?;
    let path = url.path().trim_end_matches('/').to_owned();
    let rewritten = if let Some(root) = path.strip_suffix("/interactions") {
        format!("{root}/models")
    } else if path.ends_with("/models") {
        path
    } else {
        format!("{path}/models")
    };
    url.set_path(&rewritten);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

/// 把 path 接到 base 后面（等价于 TS 的 new URL(path, base + '/')）。
///
/// 必须自己补尾部斜杠：Url::join("models") 在 base 没有斜杠时会替换最后一段
/// （https://x/api/v3 + models = https://x/api/models），把版本号吃掉。
fn join_url(base: &str, path: &str) -> Result<String, ProbeError> {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return Err(ProbeError::InvalidUrl("base URL is empty".to_owned()));
    }
    let mut normalized = trimmed.to_owned();
    if !normalized.ends_with('/') {
        normalized.push('/');
    }
    let url =
        reqwest::Url::parse(&normalized).map_err(|error| ProbeError::InvalidUrl(error.to_string()))?;
    let joined = url
        .join(path)
        .map_err(|error| ProbeError::InvalidUrl(error.to_string()))?;
    Ok(joined.to_string())
}

/// 空串就用默认值：DSH 的字段默认值本来就该是这样，但导入的外部配置可能是空串。
fn or_default<'a>(configured: &'a str, default: &'a str) -> &'a str {
    let trimmed = configured.trim();
    if trimmed.is_empty() { default } else { trimmed }
}

// ───────────────────────── 解析器（纯函数）─────────────────────────

/// Google {models:[{name:"models/gemini-…"}]} → 去掉 models/ 前缀的裸 id。
pub fn parse_google_model_ids(payload: &Value) -> Vec<String> {
    let Some(models) = payload.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in models {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        ids.push(name.strip_prefix("models/").unwrap_or(name).to_owned());
    }
    ids
}

/// OpenAI 形状 {data:[{id}]}，或 xAI 形状 {models:[{id}]}。
///
/// data 优先：两者同时出现时照 TS（test-route.ts:143）取 data，
/// 因为 /models 的规范形状是 data，models 只是 xAI 那个端点的近似。
pub fn parse_openai_model_ids(payload: &Value) -> Vec<String> {
    let entries = payload
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| payload.get("models").and_then(Value::as_array));
    let Some(entries) = entries else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries {
        let Some(id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !id.is_empty() {
            ids.push(id.to_owned());
        }
    }
    ids
}

/// DashScope {output:{models:[{model, capabilities:[…]}]}} → 图像模型 id。
///
/// 判据两层：capabilities 里有 IG（Image Generation）为准；
/// 没有这个字段时才退回按名字认（wanx / qwen-image / wan2 / image）。
/// capabilities 存在但没有 IG 的条目一律不认 —— 那是上游明确说了「我不是图像模型」，
/// 这时再按名字兜底就把文字模型混进选择器了。
pub fn parse_dashscope_image_model_ids(payload: &Value) -> Vec<String> {
    let Some(models) = payload
        .get("output")
        .and_then(|output| output.get("models"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in models {
        let Some(model) = entry.get("model").and_then(Value::as_str) else {
            continue;
        };
        if model.is_empty() {
            continue;
        }
        let capabilities = entry.get("capabilities").and_then(Value::as_array);
        let image_capable = match capabilities {
            Some(list) => list.iter().any(|value| value.as_str() == Some("IG")),
            None => {
                contains_ci(model, "wanx")
                    || contains_ci(model, "qwen-image")
                    || contains_ci(model, "wan2")
                    || contains_ci(model, "image")
            }
        };
        if image_capable {
            ids.push(model.to_owned());
        }
    }
    ids
}

// ───────────────────────── 按家的过滤器（纯函数）─────────────────────────

/// Google：id 里带 image 就算（TS 是 /image|imagen/i）。
/// imagen 本身就含 image，两个选择项里第二个是多余的 —— 照抄但注明，免得有人以为漏了。
pub fn filter_google_image_model_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| contains_ci(id, "image"))
        .cloned()
        .collect()
}

/// 官方 OpenAI：^(gpt-image|dall-e)。窄是有理由的 —— 官方目录里有 embedding/tts/realtime，
/// 宽一点就会把 gpt-4o 这种塞进图像选择器。
pub fn filter_openai_image_model_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| starts_with_ci(id, "gpt-image") || starts_with_ci(id, "dall-e"))
        .cloned()
        .collect()
}

/// 中转站：宽匹配（test-route.ts:125）。
///
/// 规则照抄成两句：
/// 1. 开头就是 dall-e / gpt-image；
/// 2. 在开头或 - _ . 之后的词首，命中一家厂商的片段。
///
/// 为什么要求「词首」而不是「包含」：中转站的目录里混着 text-embedding-3、
/// whisper-large-v3 这类 id，按包含匹配会让 sd / wan / image 在词中间误中。
pub fn filter_relay_image_model_ids(ids: &[String]) -> Vec<String> {
    ids.iter().filter(|id| relay_matches(id)).cloned().collect()
}

/// Ark（Seedream）：官方目录里还有对话模型，只认这两族（生成 + 编辑）。
pub fn filter_seedream_image_model_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| contains_ci(id, "seedream") || contains_ci(id, "seededit"))
        .cloned()
        .collect()
}

/// 智谱：GLM-Image 与 CogView 两族。
pub fn filter_zhipu_image_model_ids(ids: &[String]) -> Vec<String> {
    ids.iter()
        .filter(|id| contains_ci(id, "glm-image") || contains_ci(id, "cogview"))
        .cloned()
        .collect()
}

/// TS 那条宽正则的片段表。sd 已经覆盖 sdxl/sd3，image 已经覆盖 hunyuan-image ——
/// 冗余项照抄保留：将来 TS 改了这张表，这里能一字一字对得上。
const RELAY_FRAGMENTS: [&str; 13] = [
    "image", "imagen", "flux", "seedream", "seededit", "sd", "sdxl", "sd3", "cogview", "janus",
    "wan", "kolors", "hunyuan-image",
];

fn relay_matches(id: &str) -> bool {
    if starts_with_ci(id, "dall-e") || starts_with_ci(id, "gpt-image") {
        return true;
    }
    let lower = id.to_ascii_lowercase();
    for (index, character) in lower.char_indices() {
        // 词首 = 开头，或紧跟在分隔符之后（分隔符本身是 ASCII，+1 安全）。
        let starts_here = index == 0 || matches!(character, '-' | '_' | '.');
        if !starts_here {
            continue;
        }
        let rest = if index == 0 {
            &lower[..]
        } else {
            &lower[index + 1..]
        };
        if RELAY_FRAGMENTS
            .iter()
            .any(|fragment| rest.starts_with(fragment))
        {
            return true;
        }
    }
    false
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle)
}

fn starts_with_ci(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

// ───────────────────────── 取数 ─────────────────────────

/// 探测用客户端。follow_redirects 是照 TS 的两处不同设置：
/// 云端 redirect:'error'（不跟 —— 跟到别的主机等于把 key 交给第三方），
/// ComfyUI redirect:'follow'（本机服务，跟一下无妨）。
pub fn probe_client(follow_redirects: bool) -> Result<reqwest::Client, ProbeError> {
    let policy = if follow_redirects {
        reqwest::redirect::Policy::limited(5)
    } else {
        reqwest::redirect::Policy::none()
    };
    reqwest::Client::builder()
        .redirect(policy)
        .build()
        .map_err(|error| ProbeError::InvalidUrl(format!("HTTP client 构建失败：{error}")))
}

/// 拿到解析后的 JSON 负载，四种结局分清楚：成功 / 未授权 / 其它失败 / 连不上。
///
/// 密钥只用于脱敏：上游报错时常把自己收到的请求头抄一份回来，
/// 不抹就等于把 key 写进界面日志（redact.rs 的模块注释讲的就是这一天）。
async fn get_payload(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    api_key: Option<&str>,
    timeout: Duration,
) -> Result<Value, ProbeFailure> {
    let mut request = client.get(url).timeout(timeout);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request
        .send()
        .await
        .map_err(|error| ProbeFailure::error(error.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(ProbeFailure::unauthorized());
        }
        let body = response
            .bytes()
            .await
            .map(|bytes| bytes.slice(..bytes.len().min(ERROR_BODY_BYTES)))
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&body);
        if text.trim().is_empty() {
            return Err(ProbeFailure::error(format!("HTTP {}", status.as_u16())));
        }
        let redacted = redact_secrets(&text, &[api_key]);
        let clipped: String = redacted.chars().take(ERROR_BODY_CHARS).collect();
        return Err(ProbeFailure::error(format!(
            "HTTP {}: {clipped}",
            status.as_u16()
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| ProbeFailure::error(error.to_string()))?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(ProbeFailure::error(format!(
            "响应过大（{} 字节），不当成模型目录解析",
            bytes.len()
        )));
    }
    serde_json::from_slice::<Value>(&bytes).map_err(|_| ProbeFailure::error("响应不是有效的 JSON"))
}

/// Google：目录在 /v1beta/models，一页 1000 条。
pub async fn fetch_google_image_models(
    client: &reqwest::Client,
    config: &ImageGenConfig,
    api_key: Option<&str>,
    timeout: Duration,
) -> ModelsResult {
    let Some(api_key) = api_key else {
        return Err(ProbeFailure::missing_key());
    };
    let endpoint =
        models_endpoint(Provider::Google, config).map_err(ProbeFailure::from_probe_error)?;
    let mut url =
        reqwest::Url::parse(&endpoint).map_err(|error| ProbeFailure::error(error.to_string()))?;
    url.query_pairs_mut()
        .append_pair("pageSize", &GOOGLE_MODELS_PAGE_SIZE.to_string());
    let headers = auth_headers(Provider::Google, api_key);
    let payload = get_payload(client, url.as_str(), &headers, Some(api_key), timeout).await?;
    Ok(filter_google_image_model_ids(&parse_google_model_ids(&payload)))
}

/// OpenAI 形状的五家：openai / openai-compat / seedream / xai / zhipu。
pub async fn fetch_openai_image_models(
    client: &reqwest::Client,
    provider: Provider,
    config: &ImageGenConfig,
    api_key: Option<&str>,
    timeout: Duration,
) -> ModelsResult {
    let Some(api_key) = api_key else {
        return Err(ProbeFailure::missing_key());
    };
    let endpoint = models_endpoint(provider, config).map_err(ProbeFailure::from_probe_error)?;
    let headers = auth_headers(provider, api_key);
    let payload = get_payload(client, &endpoint, &headers, Some(api_key), timeout).await?;
    let ids = parse_openai_model_ids(&payload);
    // xAI 那个 /image-generation-models 端点本身就是图像专用的，不再过滤
    // （test-route.ts:260 的 : ids）—— 再叠一层会把它自己的目录削掉。
    let filtered = match provider {
        Provider::OpenAi => filter_openai_image_model_ids(&ids),
        Provider::OpenAiCompat => filter_relay_image_model_ids(&ids),
        Provider::Seedream => filter_seedream_image_model_ids(&ids),
        Provider::Xai => ids,
        Provider::Zhipu => filter_zhipu_image_model_ids(&ids),
        Provider::Google | Provider::DashScope => {
            return Err(ProbeFailure::error(format!(
                "{} 不走 OpenAI 形状的目录",
                provider.display_name()
            )));
        }
    };
    Ok(filtered)
}

/// DashScope：原生目录，capabilities=IG 让服务端先筛一遍（解析器还会自己再认一遍）。
pub async fn fetch_dashscope_image_models(
    client: &reqwest::Client,
    config: &ImageGenConfig,
    api_key: Option<&str>,
    timeout: Duration,
) -> ModelsResult {
    let Some(api_key) = api_key else {
        return Err(ProbeFailure::missing_key());
    };
    let endpoint =
        models_endpoint(Provider::DashScope, config).map_err(ProbeFailure::from_probe_error)?;
    let mut url =
        reqwest::Url::parse(&endpoint).map_err(|error| ProbeFailure::error(error.to_string()))?;
    url.query_pairs_mut()
        .append_pair("capabilities", "IG")
        .append_pair("page_no", "1")
        .append_pair("page_size", "100");
    let headers = auth_headers(Provider::DashScope, api_key);
    let payload = get_payload(client, url.as_str(), &headers, Some(api_key), timeout).await?;
    Ok(parse_dashscope_image_model_ids(&payload))
}

/// 按 provider 分派（test-route.ts:387-391 的那段三元表达式）。
pub async fn fetch_provider_models(
    client: &reqwest::Client,
    provider: Provider,
    config: &ImageGenConfig,
    api_key: Option<&str>,
    timeout: Duration,
) -> ModelsResult {
    match provider {
        Provider::Google => fetch_google_image_models(client, config, api_key, timeout).await,
        Provider::DashScope => fetch_dashscope_image_models(client, config, api_key, timeout).await,
        other => fetch_openai_image_models(client, other, config, api_key, timeout).await,
    }
}

/// 连通性探测（只关心通不通、钥匙对不对，不要模型列表）。
pub async fn probe_provider_connection(
    client: &reqwest::Client,
    provider: Provider,
    config: &ImageGenConfig,
    api_key: Option<&str>,
    timeout: Duration,
) -> ProbeResult {
    let Some(api_key) = api_key else {
        return Err(ProbeFailure::missing_key());
    };
    // 中转站没填地址时先报「没配地址」，不要用中转站的钥匙去打任何默认端点。
    let target = probe_target(provider, config, api_key).map_err(ProbeFailure::from_probe_error)?;
    // 探测也走「要一个 JSON」这条路：目录端点回的不是 JSON 说明那不是目录端点，
    // 对「设置卡片能不能连通」这个判断来说，这同样是失败。
    get_payload(client, &target.url, &target.headers, Some(api_key), timeout)
        .await
        .map(|_| ())
}

/// 本机 ComfyUI：不带密钥，跟随重定向，只看状态码。
pub async fn probe_comfyui_connection(
    client: &reqwest::Client,
    config: &ImageGenConfig,
    timeout: Duration,
) -> ProbeResult {
    let target = comfyui_probe_target(config).map_err(ProbeFailure::from_probe_error)?;
    let response = client
        .get(&target.url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|error| ProbeFailure::error(error.to_string()))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(ProbeFailure::error(format!(
            "HTTP {}",
            response.status().as_u16()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn default_config() -> ImageGenConfig {
        ImageGenConfig::default()
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// 一个只答一次的最小 HTTP 服务器。
    ///
    /// 为什么手写而不是拉一个 mock 库：不能改 Cargo.toml，dev-dependencies 里也没有 --
    /// 与其为了一个测试放松约束，不如用 tokio 的 net 摆一个 30 行的真服务器。
    /// 只答一次是刻意的：它同时能证明「第二次调用没有走网络」。
    async fn serve_once(status_line: &'static str, body: &'static str) -> String {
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
                    "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn every_provider_probes_its_own_catalog_endpoint() {
        let config = default_config();
        let expected = [
            (
                Provider::Google,
                "https://generativelanguage.googleapis.com/v1beta/models",
            ),
            (Provider::OpenAi, "https://api.openai.com/v1/models"),
            (
                Provider::Seedream,
                "https://ark.cn-beijing.volces.com/api/v3/models",
            ),
            (
                Provider::DashScope,
                "https://dashscope.aliyuncs.com/api/v1/models",
            ),
            (Provider::Xai, "https://api.x.ai/v1/image-generation-models"),
            (
                Provider::Zhipu,
                "https://open.bigmodel.cn/api/paas/v4/models",
            ),
        ];
        for (provider, url) in expected {
            assert_eq!(
                models_endpoint(provider, &config).expect("endpoint"),
                url,
                "{} 的目录地址不对",
                provider.slug()
            );
        }
    }

    #[test]
    fn the_google_endpoint_accepts_both_the_short_and_the_full_form() {
        let mut config = default_config();
        // 用户填到 .../v1beta
        config.google_endpoint = "https://generativelanguage.googleapis.com/v1beta".to_owned();
        assert_eq!(
            models_endpoint(Provider::Google, &config).expect("short form"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        // 用户把整条交互端点填了
        config.google_endpoint =
            "https://generativelanguage.googleapis.com/v1beta/interactions".to_owned();
        assert_eq!(
            models_endpoint(Provider::Google, &config).expect("full form"),
            "https://generativelanguage.googleapis.com/v1beta/models"
        );
        // 带尾斜杠与自定义路径
        config.google_endpoint = "https://proxy.example.com/gemini/v1beta/interactions/".to_owned();
        assert_eq!(
            models_endpoint(Provider::Google, &config).expect("trailing slash"),
            "https://proxy.example.com/gemini/v1beta/models"
        );
        // 已经是目录地址时不该再叠一层
        config.google_endpoint = "https://proxy.example.com/gemini/v1beta/models".to_owned();
        assert_eq!(
            models_endpoint(Provider::Google, &config).expect("already models"),
            "https://proxy.example.com/gemini/v1beta/models"
        );
    }

    #[test]
    fn the_relay_row_without_an_address_errors_instead_of_falling_back() {
        let config = default_config();
        assert_eq!(
            models_endpoint(Provider::OpenAiCompat, &config),
            Err(ProbeError::MissingBaseUrl),
            "空地址必须报错，不能悄悄去打 api.openai.com"
        );
        assert_eq!(
            probe_target(Provider::OpenAiCompat, &config, "relay-key").map(|target| target.url),
            Err(ProbeError::MissingBaseUrl)
        );

        let mut configured = config;
        configured.openai_compat_base_url = "https://relay.example.com/v1".to_owned();
        assert_eq!(
            models_endpoint(Provider::OpenAiCompat, &configured).expect("relay"),
            "https://relay.example.com/v1/models"
        );
    }

    #[test]
    fn google_auth_uses_its_own_header_and_everyone_else_uses_bearer() {
        let config = default_config();
        let google = probe_target(Provider::Google, &config, "gm-key").expect("google target");
        assert_eq!(
            google.headers,
            vec![("x-goog-api-key".to_owned(), "gm-key".to_owned())]
        );
        for provider in [
            Provider::OpenAi,
            Provider::OpenAiCompat,
            Provider::Seedream,
            Provider::DashScope,
            Provider::Xai,
            Provider::Zhipu,
        ] {
            let mut config = default_config();
            config.openai_compat_base_url = "https://relay.example.com/v1".to_owned();
            let target = probe_target(provider, &config, "k").expect("target");
            assert_eq!(
                target.headers,
                vec![("authorization".to_owned(), "Bearer k".to_owned())],
                "{} 该用 Bearer",
                provider.slug()
            );
        }
    }

    #[test]
    fn comfyui_is_probed_on_system_stats_without_any_credential() {
        let config = default_config();
        let target = comfyui_probe_target(&config).expect("comfyui target");
        assert_eq!(target.url, "http://127.0.0.1:8188/system_stats");
        assert!(target.headers.is_empty(), "本机服务不该带密钥");
    }

    #[test]
    fn google_ids_lose_their_models_prefix() {
        let payload = json!({
            "models": [
                {"name": "models/gemini-3.1-flash-image"},
                {"name": "gemini-2.5-pro"},
                {"noName": true}
            ]
        });
        assert_eq!(
            parse_google_model_ids(&payload),
            ids(&["gemini-3.1-flash-image", "gemini-2.5-pro"])
        );
        assert!(parse_google_model_ids(&json!({"nope": []})).is_empty());
    }

    #[test]
    fn openai_payloads_read_data_or_models_with_data_winning() {
        assert_eq!(
            parse_openai_model_ids(&json!({"data": [{"id": "dall-e-3"}, {"id": ""}, {"x": 1}]})),
            ids(&["dall-e-3"])
        );
        assert_eq!(
            parse_openai_model_ids(&json!({"models": [{"id": "grok-imagine-image"}]})),
            ids(&["grok-imagine-image"]),
            "xAI 的目录挂在 models 上"
        );
        assert_eq!(
            parse_openai_model_ids(&json!({
                "data": [{"id": "from-data"}],
                "models": [{"id": "from-models"}]
            })),
            ids(&["from-data"]),
            "两者同时出现时照 TS 取 data"
        );
        assert!(parse_openai_model_ids(&json!({"object": "list"})).is_empty());
    }

    #[test]
    fn dashscope_trusts_the_capability_flag_before_the_name() {
        let payload = json!({
            "output": {
                "models": [
                    {"model": "wanx-v1", "capabilities": ["IG"]},
                    {"model": "qwen-image-3.0"},
                    {"model": "qwen-max", "capabilities": ["TG"]},
                    {"model": "text-embedding-v3"}
                ]
            }
        });
        assert_eq!(
            parse_dashscope_image_model_ids(&payload),
            ids(&["wanx-v1", "qwen-image-3.0"]),
            "写了 capabilities 但不是 IG 的条目不能靠名字兜底"
        );
        assert!(parse_dashscope_image_model_ids(&json!({"output": {}})).is_empty());
    }

    #[test]
    fn the_official_openai_filter_stays_narrow() {
        let catalog = ids(&[
            "gpt-image-1",
            "gpt-image-2",
            "dall-e-3",
            "gpt-4o",
            "gpt-4o-mini",
            "text-embedding-3-large",
            "tts-1",
        ]);
        assert_eq!(
            filter_openai_image_model_ids(&catalog),
            ids(&["gpt-image-1", "gpt-image-2", "dall-e-3"])
        );
    }

    #[test]
    fn the_relay_filter_only_matches_at_a_word_start() {
        let catalog = ids(&[
            "flux-schnell",
            "flux1-dev",
            "sd-xl",
            "sdxl-turbo",
            "stable-diffusion-xl",
            "seedream-5-0",
            "seededit-3-0",
            "cogview-4",
            "janus-pro-7b",
            "wanx2.1-t2i",
            "kolors",
            "hunyuan-image-3",
            "gpt-image-2",
            "dall-e-3",
            "grok-imagine-image",
            "text-embedding-3-large",
            "whisper-large-v3",
            "gpt-4o",
            "soulmate-chat",
        ]);
        assert_eq!(
            filter_relay_image_model_ids(&catalog),
            ids(&[
                "flux-schnell",
                "flux1-dev",
                "sd-xl",
                "sdxl-turbo",
                "seedream-5-0",
                "seededit-3-0",
                "cogview-4",
                "janus-pro-7b",
                "wanx2.1-t2i",
                "kolors",
                "hunyuan-image-3",
                "gpt-image-2",
                "dall-e-3",
                "grok-imagine-image",
            ]),
            "注意 stable-diffusion-xl 不在里面：TS 的正则也只在词首认 sd"
        );
    }

    #[test]
    fn ark_and_zhipu_keep_their_own_families() {
        let ark = ids(&[
            "doubao-seedream-5-0-260128",
            "doubao-seededit-3-0",
            "doubao-pro-32k",
        ]);
        assert_eq!(
            filter_seedream_image_model_ids(&ark),
            ids(&["doubao-seedream-5-0-260128", "doubao-seededit-3-0"])
        );
        let zhipu = ids(&["glm-image", "glm-4v", "cogview-4", "glm-4-plus"]);
        assert_eq!(
            filter_zhipu_image_model_ids(&zhipu),
            ids(&["glm-image", "cogview-4"])
        );
        assert_eq!(
            filter_google_image_model_ids(&ids(&["gemini-3.1-flash-image", "gemini-2.5-pro"])),
            ids(&["gemini-3.1-flash-image"])
        );
    }

    #[tokio::test]
    async fn a_missing_key_is_reported_before_any_request() {
        let client = probe_client(false).expect("client");
        let config = default_config();
        let failure = fetch_openai_image_models(
            &client,
            Provider::OpenAi,
            &config,
            None,
            PROBE_TIMEOUT,
        )
        .await
        .expect_err("没密钥就该失败");
        assert_eq!(failure.reason, ProbeReason::MissingKey);
        assert_eq!(failure.reason.as_str(), "missing-key");
    }

    #[tokio::test]
    async fn a_401_is_classified_as_unauthorized_without_echoing_the_body() {
        let base = serve_once("401 Unauthorized", "{\"error\":\"nope\"}").await;
        let mut config = default_config();
        config.openai_compat_base_url = format!("{base}/v1");
        let client = probe_client(false).expect("client");
        let failure = fetch_openai_image_models(
            &client,
            Provider::OpenAiCompat,
            &config,
            Some("relay-key"),
            PROBE_TIMEOUT,
        )
        .await
        .expect_err("401 应失败");
        assert_eq!(failure.reason, ProbeReason::Unauthorized);
        assert_eq!(failure.message, None, "未授权不该把上游正文带出来");
    }

    #[tokio::test]
    async fn a_500_reports_the_status_with_the_key_redacted() {
        let base = serve_once(
            "500 Internal Server Error",
            "{\"error\":\"bad key sk-test-secret-123\"}",
        )
        .await;
        let mut config = default_config();
        config.openai_compat_base_url = format!("{base}/v1");
        let client = probe_client(false).expect("client");
        let failure = fetch_openai_image_models(
            &client,
            Provider::OpenAiCompat,
            &config,
            Some("sk-test-secret-123"),
            PROBE_TIMEOUT,
        )
        .await
        .expect_err("500 应失败");
        let message = failure.message.clone().unwrap_or_default();
        assert_eq!(failure.reason, ProbeReason::Error);
        assert!(message.contains("HTTP 500"), "缺状态码：{message}");
        assert!(
            !message.contains("sk-test-secret-123"),
            "密钥泄进了错误信息：{message}"
        );
        assert!(message.contains("[REDACTED]"), "该抹的地方没抹：{message}");
    }

    #[tokio::test]
    async fn a_relay_catalog_is_fetched_and_filtered_over_loopback() {
        let base = serve_once(
            "200 OK",
            "{\"data\":[{\"id\":\"dall-e-3\"},{\"id\":\"flux-schnell\"},{\"id\":\"text-embedding-3-large\"}]}",
        )
        .await;
        let mut config = default_config();
        config.openai_compat_base_url = format!("{base}/v1");
        let client = probe_client(false).expect("client");
        let models = fetch_openai_image_models(
            &client,
            Provider::OpenAiCompat,
            &config,
            Some("relay-key"),
            PROBE_TIMEOUT,
        )
        .await
        .expect("目录应取回");
        assert_eq!(models, ids(&["dall-e-3", "flux-schnell"]));
    }

    #[tokio::test]
    async fn a_body_that_is_not_json_is_an_error_not_an_empty_catalog() {
        let base = serve_once("200 OK", "<html>proxy login</html>").await;
        let mut config = default_config();
        config.openai_compat_base_url = format!("{base}/v1");
        let client = probe_client(false).expect("client");
        let failure = fetch_openai_image_models(
            &client,
            Provider::OpenAiCompat,
            &config,
            Some("relay-key"),
            PROBE_TIMEOUT,
        )
        .await
        .expect_err("不是 JSON 就该报错");
        assert_eq!(failure.reason, ProbeReason::Error);
        assert!(
            failure
                .message
                .unwrap_or_default()
                .contains("不是有效的 JSON"),
            "报错该说清是形状不对，而不是悄悄当成空目录"
        );
    }

    /// 原样回一段 HTTP 响应（要自定义响应头时用）。
    async fn serve_raw(response: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0u8; 4096];
                let _ = socket.read(&mut buffer).await;
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            }
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_so_the_key_cannot_be_forwarded() {
        // TS 的 tests/test-route.spec.ts:323 专门钉过这条：key 不能跟着重定向走到别的地址。
        // 这里用「302 直接被当成失败」来钉 —— 若真跟了，报错会变成到 127.0.0.1:9 的连接失败，
        // 消息里就不会有 HTTP 302。
        let base = serve_raw(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/v1/models\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )
        .await;
        let mut config = default_config();
        config.openai_compat_base_url = format!("{base}/v1");
        let client = probe_client(false).expect("client");
        let failure = fetch_openai_image_models(
            &client,
            Provider::OpenAiCompat,
            &config,
            Some("relay-key"),
            PROBE_TIMEOUT,
        )
        .await
        .expect_err("重定向不该被当成目录");
        let message = failure.message.unwrap_or_default();
        assert!(
            message.contains("HTTP 302"),
            "探测不该跟随重定向（跟了就等于把 key 交给第三方），实际：{message}"
        );
    }
}
