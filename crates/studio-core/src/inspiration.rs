//! 灵感库：内置快照的索引/筛选/版本锁定 + 「维度构图」提示词拼装。
//!
//! 照 dsh-image-gen 的 src/inspiration.ts（278 行）与 src/baoyu-compose.ts（182 行）转写。
//!
//! ★ 为什么快照要钉版本、而不是每次现去上游拿：灵感库是界面上一按就要出一屏的东西。
//!   每次点开都依赖 GitHub 的可达性与速率，界面就会时快时慢、时有时无；
//!   所以内置一份、把版本写死（commit sha + updatedAt），刷新是显式动作，不是渲染前提。
//!
//! ★ 为什么图片路径不许出这个模块：TS 侧只让浏览器传 (sourceId, caseId)，服务端自己拼 URL
//!   （inspiration-route.ts:66-92）。因为一旦路径能由客户端提供，就等于开了
//!   「拿服务端当代理去拉任意 URL」的口子。这里把 image_path 标成 skip_serializing ——
//!   它连序列化都出不去，比 TS 侧「复制一份再把字段删掉」更硬。
//!
//! ★ 数据体积（2026-11-30 实测，这是「搬不搬」的判断依据）：
//!   - inspiration/data/awesome-gpt-image-2.json  1_338_334 B  → 未搬，见「五、内置快照」
//!   - inspiration/data/handraw-style.json          474_092 B  → 未搬
//!   - inspiration/data/baoyu-compose.json           22_797 B  → 已内联，见 BAOYU_COMPOSE_JSON
//!   前两份是上千条案例的素材索引（每条提示词上限 8KB），搬进来会把一个逻辑模块
//!   变成一兆多的数据转储；后一份只有 31 个维度选项，却是拼装逻辑的全部语义来源 ——
//!   不搬它，compose 只能产出占位符，等于没转。

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// ─────────────────────────── 一、来源版本与上限 ───────────────────────────

/// 对外目录的结构版本；TS 那边是字面量 1（inspiration.ts:62）。
pub const INSPIRATION_SCHEMA_VERSION: u32 = 1;

pub const INSPIRATION_SOURCE_ID: &str = "awesome-gpt-image-2";
pub const INSPIRATION_SOURCE_LABEL: &str = "GPT Image 2 案例库";
pub const INSPIRATION_SOURCE_VERSION: &str = "c7d293963b21c60bf338003915438cc5c39dd3ca";
pub const INSPIRATION_SOURCE_UPDATED_AT: &str = "2026-08-28T10:24:55Z";
pub const INSPIRATION_SOURCE_REPOSITORY: &str =
    "https://github.com/freestylefly/awesome-gpt-image-2";
/// 案例图片的公开镜像，取图时排在 GitHub 之前（inspiration-route.ts:223）。
/// 本模块只钉这个常量，取图那条瀑布在 route 层，不在这个文件里。
pub const INSPIRATION_SOURCE_IMAGE_MIRROR: &str = "https://gpt-image2.canghe.ai";

pub const HANDDRAW_SOURCE_ID: &str = "handraw-style";
pub const HANDDRAW_SOURCE_LABEL: &str = "手绘风格图鉴";
pub const HANDDRAW_SOURCE_VERSION: &str = "50998b094866e22007001161bca12c892a3796b1";
pub const HANDDRAW_SOURCE_UPDATED_AT: &str = "2026-09-27T14:24:28+08:00";
pub const HANDDRAW_SOURCE_REPOSITORY: &str = "https://github.com/yang0/handraw-style";
/// 图片来源的修订号：上游钉死的提交不变，但被引用的图片路径会变。
/// 浏览器的持久图片缓存按这个值做键，图片一换就得跟着改（照 inspiration.ts:23-29）。
pub const HANDDRAW_IMAGE_REVISION: &str = "3";

/// 一份快照能带的案例上限。超过就整份判无效，而不是截断 ——
/// 超限说明拿到的是别的东西（或上游换了结构），截断会把它当正常数据继续用。
pub const MAX_INSPIRATION_CASES: usize = 2_000;

/// 搜索默认返回条数（照 inspiration.ts:200-201）。
pub const DEFAULT_INSPIRATION_SEARCH_HITS: usize = 8;
/// 搜索条数上限：给模型看的一段文本里塞 20 条完整提示词已经够长。
pub const MAX_INSPIRATION_SEARCH_HITS: usize = 20;

// ─────────────────────────── 二、目录类型 ───────────────────────────

/// 一条灵感案例（已解析形态，含内部图片路径）。
///
/// ★ image_path 标 skip_serializing 是刻意的：TS 侧靠 publicInspirationCatalog
///   复制一份再删字段，漏一次就把内部路径泄给前端；这里让序列化本身不可能带出去。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspirationCase {
    pub id: String,
    pub title: String,
    pub image_alt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_url: Option<String>,
    pub prompt: String,
    pub prompt_preview: String,
    pub category: String,
    pub styles: Vec<String>,
    pub scenes: Vec<String>,
    pub featured: bool,
    /// 形如 /images/case544.jpg；只在本模块内部存在。
    #[serde(skip_serializing)]
    pub image_path: String,
}

/// 一个来源（已解析形态，cases 已带上 image_path）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspirationSource {
    pub id: String,
    pub label: String,
    pub repository: String,
    pub version: String,
    /// TS 侧声明了却从未赋值，取回快照后才由调用方写入（inspiration-route.ts:202）。
    /// 保留这个字段，是为了让那条「将来用 manifest 校验」的路径不必改结构。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_revision: Option<String>,
    pub categories: Vec<String>,
    pub styles: Vec<String>,
    pub scenes: Vec<String>,
    pub cases: Vec<InspirationCase>,
}

/// 整份目录。序列化它得到的就是「公开目录」（image_path 已被 skip_serializing 挡住）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspirationCatalog {
    pub schema_version: u32,
    pub sources: Vec<InspirationSource>,
}

/// 一条模型可直接用的搜索命中：案例在哪 + 完整可复用提示词。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspirationSearchHit {
    pub source_id: String,
    pub source_label: String,
    pub id: String,
    pub title: String,
    pub category: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Default)]
pub struct InspirationSearchRequest {
    /// 大小写不敏感的子串，匹配标题/提示词/分类/风格/场景；空串匹配全部。
    pub query: String,
    /// 只搜某一个来源。
    pub source_id: Option<String>,
    /// 只搜某一个精确分类名。
    pub category: Option<String>,
    /// 默认 8，夹在 1 到 20 之间。
    pub limit: Option<usize>,
}

/// 命中结果。total 是「限制之前」的总数 —— 让调用方能判断该不该收窄条件，
/// 而不是盲目重查（照 inspiration.ts:194-198）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspirationSearchResult {
    pub total: usize,
    pub hits: Vec<InspirationSearchHit>,
}

/// 快照解析失败。文案照 TS 的 throw new Error 原文抄 ——
/// 这些串会经 HTTP 回到界面，改一个字就等于改对外口径。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InspirationError {
    #[error("素材索引不是合法 JSON")]
    MalformedSnapshot,
    #[error("素材索引案例数量无效")]
    InvalidCaseCount,
    #[error("素材索引不包含可用案例")]
    NoUsableCases,
}

// ─────────────────────────── 三、防御式解析 ───────────────────────────

/// 只有 JSON 对象才当记录看；数组与标量一律当「没有」。
fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// 取字符串、去首尾空白、截到 max_length。
///
/// ★ 截断按字符数，不按字节 —— TS 的 slice 数的是 UTF-16 码元，这里是 Unicode 标量。
///   中文都在 BMP 内，两者一致；只有 emoji 这类代理对会差一格（未确认是否需要逐位对齐）。
fn text(value: Option<&Value>, max_length: usize) -> String {
    match value {
        Some(Value::String(raw)) => raw.trim().chars().take(max_length).collect(),
        _ => String::new(),
    }
}

fn optional_text(value: Option<&Value>, max_length: usize) -> Option<String> {
    let result = text(value, max_length);
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// 标签数组：逐项裁剪、去空、去重、限个数（照 inspiration.ts:247-260）。
fn strings(value: Option<&Value>, max_items: usize, max_length: usize) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<String> = Vec::new();
    for item in items {
        let normalized = text(Some(item), max_length);
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        result.push(normalized);
        if result.len() == max_items {
            break;
        }
    }
    result
}

/// 只收 /images/ 下面、扩展名在白名单里的站内路径（照 inspiration.ts:262-268 的正则）。
///
/// ★ 为什么手写而不引入 regex：本 crate 没有 regex 依赖，而这里要判断的东西只有四条
///   （前缀、字符集、不许 ..、扩展名），手写比一条正则更好读，也不会为了一个校验拉进一个库。
fn safe_image_path(value: Option<&Value>) -> Option<String> {
    let Some(Value::String(raw)) = value else {
        return None;
    };
    let path = raw.trim();
    let rest = path.strip_prefix("/images/")?;
    if path.contains("..") {
        return None;
    }
    let mut chars = rest.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if !rest
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '/' | '-'))
    {
        return None;
    }
    let lowered = path.to_ascii_lowercase();
    if [".png", ".jpg", ".jpeg", ".webp"]
        .iter()
        .any(|ext| lowered.ends_with(ext))
    {
        Some(path.to_string())
    } else {
        None
    }
}

/// 只放行 http/https 的绝对 URL（照 inspiration.ts:270-278）。
///
/// ★ 为什么必须在这里挡：快照是外部仓库的内容，一条 javascript: 或 data: 进到
///   前端就是一次可点的注入面。用 reqwest 的 Url 顺便拿到 TS 侧 new URL 的规范化行为。
fn safe_http_url(value: Option<&Value>) -> Option<String> {
    let Some(Value::String(raw)) = value else {
        return None;
    };
    // TS 量的是 UTF-16 长度，这里量字节；非 ASCII URL 会提前一点被挡（未确认是否需要对齐）。
    if raw.len() > 2_000 {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    match url.scheme() {
        "http" | "https" => Some(url.to_string()),
        _ => None,
    }
}

/// 解析来源时由调用方钉住的那几个元数据（TS 的 InspirationSourceMeta）。
struct SourceMeta<'a> {
    id: &'a str,
    label: &'a str,
    repository: &'a str,
    version: &'a str,
    updated_at: Option<&'a str>,
    image_revision: Option<&'a str>,
}

/// 解析一份快照文档。
///
/// ★ 为什么逐条丢弃而不是整体失败：一份 2000 条的索引里有一条坏路径，
///   整个灵感库就空白了 —— 代价远大于那一条。但「一条都不剩」必须报错，
///   因为那说明拿到的东西根本不是这个格式。
fn parse_inspiration_source(
    value: &Value,
    meta: SourceMeta<'_>,
) -> Result<InspirationSource, InspirationError> {
    let document = record(Some(value));
    let cases: &[Value] = document
        .and_then(|doc| doc.get("cases"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if cases.is_empty() || cases.len() > MAX_INSPIRATION_CASES {
        return Err(InspirationError::InvalidCaseCount);
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut parsed_cases: Vec<InspirationCase> = Vec::new();
    for candidate in cases {
        let entry = record(Some(candidate));
        let get = |key: &str| entry.and_then(|map| map.get(key));
        // TS 用 String(entry?.id ?? '')，数字 id 也会被转成字符串；
        // 这里只收字符串 —— 上游 id 全是字符串，多一条兼容路径反而模糊了契约。
        let id = match get("id") {
            Some(Value::String(raw)) => raw.trim().to_string(),
            _ => String::new(),
        };
        let title = text(get("title"), 240);
        let prompt = text(get("prompt"), 8_000);
        let Some(image_path) = safe_image_path(get("image")) else {
            continue;
        };
        if id.is_empty() || title.is_empty() || prompt.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.insert(id.clone());
        let prompt_preview = {
            let given = text(get("promptPreview"), 600);
            if given.is_empty() {
                prompt.chars().take(280).collect()
            } else {
                given
            }
        };
        let image_alt = {
            let given = text(get("imageAlt"), 320);
            if given.is_empty() {
                title.clone()
            } else {
                given
            }
        };
        let category = {
            let given = text(get("category"), 120);
            if given.is_empty() {
                "Other Use Cases".to_string()
            } else {
                given
            }
        };
        parsed_cases.push(InspirationCase {
            id,
            title,
            image_alt,
            source_label: optional_text(get("sourceLabel"), 240),
            source_url: safe_http_url(get("sourceUrl")),
            github_url: safe_http_url(get("githubUrl")),
            prompt,
            prompt_preview,
            category,
            styles: strings(get("styles"), 64, 60),
            scenes: strings(get("scenes"), 64, 60),
            featured: matches!(get("featured"), Some(Value::Bool(true))),
            image_path,
        });
    }
    if parsed_cases.is_empty() {
        return Err(InspirationError::NoUsableCases);
    }

    Ok(InspirationSource {
        id: meta.id.to_string(),
        label: meta.label.to_string(),
        // 快照里自带的仓库地址优先，坏 URL 回落到钉住的那一个。
        repository: safe_http_url(document.and_then(|doc| doc.get("repository")))
            .unwrap_or_else(|| meta.repository.to_string()),
        version: meta.version.to_string(),
        integrity_sha256: None,
        updated_at: optional_text(document.and_then(|doc| doc.get("updatedAt")), 60)
            .or_else(|| meta.updated_at.map(str::to_string)),
        image_revision: meta.image_revision.map(str::to_string),
        categories: strings(document.and_then(|doc| doc.get("categories")), 80, 120),
        styles: strings(document.and_then(|doc| doc.get("styles")), 80, 120),
        scenes: strings(document.and_then(|doc| doc.get("scenes")), 80, 120),
        cases: parsed_cases,
    })
}

/// 解析一份 awesome-gpt-image-2 快照。
///
/// ★ version / updated_at 为什么是参数：运行时刷新时版本要换成刚取到的那次提交
///   （inspiration-route.ts:196 传 sha），钉死的常量只是内置快照的默认值。
///   None 就用常量，与 TS 的默认参数一致。
pub fn parse_inspiration_snapshot(
    value: &Value,
    version: Option<&str>,
    updated_at: Option<&str>,
) -> Result<InspirationCatalog, InspirationError> {
    let source = parse_inspiration_source(
        value,
        SourceMeta {
            id: INSPIRATION_SOURCE_ID,
            label: INSPIRATION_SOURCE_LABEL,
            repository: INSPIRATION_SOURCE_REPOSITORY,
            version: version.unwrap_or(INSPIRATION_SOURCE_VERSION),
            updated_at: updated_at.or(Some(INSPIRATION_SOURCE_UPDATED_AT)),
            image_revision: None,
        },
    )?;
    Ok(InspirationCatalog {
        schema_version: INSPIRATION_SCHEMA_VERSION,
        sources: vec![source],
    })
}

/// 对外目录（照 publicInspirationCatalog）。
/// 序列化这条路本身就不会带 image_path，这里只是把这件事说成一个有名字的动作。
pub fn public_inspiration_catalog(catalog: &InspirationCatalog) -> Value {
    serde_json::to_value(catalog).expect("灵感目录只含字符串与数组，序列化不可能失败")
}

/// 按 (sourceId, caseId) 找一条（照 findInspirationCase）。
pub fn find_inspiration_case<'a>(
    catalog: &'a InspirationCatalog,
    source_id: &str,
    case_id: &str,
) -> Option<&'a InspirationCase> {
    let source = catalog.sources.iter().find(|item| item.id == source_id)?;
    source.cases.iter().find(|item| item.id == case_id)
}

/// 搜可复用提示词（照 searchInspirationCases）。
///
/// ★ 为什么空查询也照样返回、只是有上限：界面上「找灵感」点开时还没输入，
///   此时要的是一屏候选而不是空白；total 同时告诉你库里还有多少条可翻。
pub fn search_inspiration_cases(
    catalog: &InspirationCatalog,
    request: &InspirationSearchRequest,
) -> InspirationSearchResult {
    let limit = request
        .limit
        .unwrap_or(DEFAULT_INSPIRATION_SEARCH_HITS)
        .clamp(1, MAX_INSPIRATION_SEARCH_HITS);
    let query = request.query.trim().to_lowercase();
    let mut hits: Vec<InspirationSearchHit> = Vec::new();
    for source in &catalog.sources {
        if request
            .source_id
            .as_deref()
            .is_some_and(|wanted| source.id != wanted)
        {
            continue;
        }
        for item in &source.cases {
            if request
                .category
                .as_deref()
                .is_some_and(|wanted| item.category != wanted)
            {
                continue;
            }
            if !query.is_empty() && !matches_query(item, &query) {
                continue;
            }
            hits.push(InspirationSearchHit {
                source_id: source.id.clone(),
                source_label: source.label.clone(),
                id: item.id.clone(),
                title: item.title.clone(),
                category: item.category.clone(),
                prompt: item.prompt.clone(),
            });
        }
    }
    let total = hits.len();
    hits.truncate(limit);
    InspirationSearchResult { total, hits }
}

fn matches_query(item: &InspirationCase, query: &str) -> bool {
    std::iter::once(&item.title)
        .chain(std::iter::once(&item.prompt))
        .chain(std::iter::once(&item.category))
        .chain(item.styles.iter())
        .chain(item.scenes.iter())
        .any(|value| value.to_lowercase().contains(query))
}

// ─────────────────────────── 四、内置快照（占位集） ───────────────────────────

/// ★ 这两个常量是占位集，不是真数据。
///
/// 真快照 1.34 MB / 474 KB（上千条案例、每条提示词上限 8KB），按「大块数据先别搬」暂不入库；
/// 但解析这条路必须照常跑起来 —— 它才是要交付的代码（截断、去重、坏路径丢弃、坏 URL 回落）。
/// 所以这里放 5 条能过校验的样本，让 bundled_catalog 每天都真正走一遍解析。
///
/// 搬真数据时只换这两个常量，其余代码一行不用动。
const PLACEHOLDER_GPT_IMAGE_SNAPSHOT: &str = r##"{
  "repository": "https://github.com/freestylefly/awesome-gpt-image-2",
  "updatedAt": "2026-08-28T10:24:55Z",
  "categories": ["海报与封面", "产品与商业"],
  "styles": ["扁平矢量", "绘画感"],
  "scenes": ["清晨", "街角"],
  "cases": [
    {
      "id": "gpt-placeholder-morning-cafe",
      "title": "晨光里的咖啡馆",
      "imageAlt": "窗边的咖啡杯与斜射进来的晨光",
      "prompt": "A quiet cafe corner in soft morning light, a ceramic cup on a wooden table, long shadows across the linen cloth, muted warm palette, painterly finish",
      "promptPreview": "晨光咖啡馆",
      "category": "海报与封面",
      "styles": ["绘画感", "暖色"],
      "scenes": ["清晨"],
      "featured": true,
      "image": "/images/gpt-placeholder-morning-cafe.jpg",
      "sourceUrl": "https://example.invalid/case/morning-cafe",
      "githubUrl": "https://example.invalid/repo/morning-cafe"
    },
    {
      "id": "gpt-placeholder-product-bottle",
      "title": "玻璃瓶产品图",
      "imageAlt": "浅灰背景上的玻璃瓶",
      "prompt": "A single glass bottle centered on a pale grey seamless background, soft top light, crisp reflections, minimal props, commercial product photography",
      "category": "产品与商业",
      "styles": ["扁平矢量"],
      "scenes": ["街角"],
      "image": "/images/gpt-placeholder-product-bottle.png"
    },
    {
      "id": "gpt-placeholder-typography-poster",
      "title": "文字主导海报",
      "imageAlt": "以巨大字形为主的极简海报",
      "prompt": "An oversized single word fills most of the canvas, tight letter spacing, high contrast against an off-white field, one thin rule under the word",
      "category": "海报与封面",
      "styles": ["扁平矢量"],
      "scenes": [],
      "featured": false,
      "image": "/images/gpt-placeholder-typography-poster.webp"
    }
  ]
}"##;

const PLACEHOLDER_HANDDRAW_SNAPSHOT: &str = r##"{
  "repository": "https://github.com/yang0/handraw-style",
  "updatedAt": "2026-09-27T14:24:28+08:00",
  "categories": ["日本作者", "信息图"],
  "styles": ["粉笔", "手绘"],
  "scenes": ["黑板", "信纸"],
  "cases": [
    {
      "id": "handraw-placeholder-chalk-board",
      "title": "黑板粉笔示意图",
      "imageAlt": "深色黑板上的粉笔线条示意",
      "prompt": "Chalk diagram on a dark board, wobbly hand-drawn arrows, dust around each stroke, a wooden frame at the edge",
      "promptPreview": "黑板粉笔",
      "category": "信息图",
      "styles": ["粉笔"],
      "scenes": ["黑板"],
      "featured": true,
      "image": "/images/handraw-placeholder-chalk-board.png"
    },
    {
      "id": "handraw-placeholder-letter",
      "title": "信纸上的手绘小图",
      "imageAlt": "横线信纸角落的手绘小插画",
      "prompt": "A small hand-drawn vignette in the corner of ruled letter paper, fine ink lines, one spot of watercolour, generous white space",
      "category": "日本作者",
      "styles": ["手绘"],
      "scenes": ["信纸"],
      "image": "/images/handraw-placeholder-letter.jpg"
    }
  ]
}"##;

/// 内置目录（照 BUNDLED_INSPIRATION_CATALOG）。
///
/// ★ 为什么只构建一次：这是不可变的编译期数据，重复解析纯属浪费；
///   而 expect 在这里是成立的 —— 占位集写死在源码里，解析不出来是构建期错误，不是运行时输入。
pub fn bundled_catalog() -> &'static InspirationCatalog {
    static CATALOG: OnceLock<InspirationCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| build_bundled_catalog().expect("内置灵感快照占位集必须可解析"))
}

fn build_bundled_catalog() -> Result<InspirationCatalog, InspirationError> {
    let gpt: Value = serde_json::from_str(PLACEHOLDER_GPT_IMAGE_SNAPSHOT)
        .map_err(|_| InspirationError::MalformedSnapshot)?;
    let handdraw: Value = serde_json::from_str(PLACEHOLDER_HANDDRAW_SNAPSHOT)
        .map_err(|_| InspirationError::MalformedSnapshot)?;
    let gpt_source = parse_inspiration_source(
        &gpt,
        SourceMeta {
            id: INSPIRATION_SOURCE_ID,
            label: INSPIRATION_SOURCE_LABEL,
            repository: INSPIRATION_SOURCE_REPOSITORY,
            version: INSPIRATION_SOURCE_VERSION,
            updated_at: Some(INSPIRATION_SOURCE_UPDATED_AT),
            image_revision: None,
        },
    )?;
    let handdraw_source = parse_inspiration_source(
        &handdraw,
        SourceMeta {
            id: HANDDRAW_SOURCE_ID,
            label: HANDDRAW_SOURCE_LABEL,
            repository: HANDDRAW_SOURCE_REPOSITORY,
            version: HANDDRAW_SOURCE_VERSION,
            updated_at: Some(HANDDRAW_SOURCE_UPDATED_AT),
            image_revision: Some(HANDDRAW_IMAGE_REVISION),
        },
    )?;
    Ok(InspirationCatalog {
        schema_version: INSPIRATION_SCHEMA_VERSION,
        sources: vec![gpt_source, handdraw_source],
    })
}

// ─────────────────────────── 五、维度构图（baoyu-compose） ───────────────────────────

/// 伪来源 id：选到它就切到「维度构图」模式（照 baoyu-compose.ts:9）。
pub const BAOYU_COMPOSER_SOURCE_ID: &str = "baoyu-compose";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuPaletteColor {
    pub role: String,
    pub name: String,
    pub hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuPair {
    pub name: String,
    pub a: String,
    pub b: String,
    pub feel: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuPalette {
    pub id: String,
    pub tagline: String,
    pub colors: Vec<BaoyuPaletteColor>,
    pub decorative_hints: Vec<String>,
    pub best_for: String,
    /// 只有双色调那一档带配对建议；字段缺失与空数组在 TS 里含义不同
    /// （undefined 不出提示、[] 会出一行空的），所以用 Option 保留这个区别。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairs: Option<Vec<BaoyuPair>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuRendering {
    pub id: String,
    pub tagline: String,
    pub lines: Vec<String>,
    pub texture: Vec<String>,
    pub depth: Vec<String>,
    pub elements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuType {
    pub id: String,
    pub description: String,
    pub composition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuMood {
    pub id: String,
    pub application: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuTextLevel {
    pub id: String,
    pub area: String,
}

/// 五个维度的选择。text 是文量档位（none / title-only / title-subtitle / text-rich）。
///
/// ★ 字段为什么叫 kind：type 是 Rust 关键字。对外仍然序列化成 "type"，
///   前端字段名一个字都不用改。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaoyuSelection {
    #[serde(rename = "type")]
    pub kind: String,
    pub palette: String,
    pub rendering: String,
    pub text: String,
    pub mood: String,
    pub title: String,
}

/// 拼装失败。文案照 TS 的 throw new Error 原文 —— 界面按这些串判分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BaoyuComposeError {
    #[error("invalid-baoyu-selection")]
    InvalidSelection,
    #[error("baoyu-title-required")]
    TitleRequired,
}

/// 内置的 31 个维度选项。
///
/// ★ 为什么是内联字符串而不是 include_str!：本次任务是「只改 inspiration.rs」，
///   加一个同目录的 .json 就是第二个文件。等约束放开，这里换成 include_str! 即可，
///   其它代码不用动（解析入口就是下面这个 OnceLock）。
///
/// 数据来自 JimLiu/baoyu-skills 的 baoyu-cover-image skill（MIT，照 baoyu-compose.ts:1-5）。
/// source 字段是上游署名，不参与运行，所以不声明 —— serde 默认忽略未知字段。
const BAOYU_COMPOSE_JSON: &str = r##"{
  "source": "JimLiu/baoyu-skills baoyu-cover-image skill (MIT)",
  "types": [
    {
      "id": "hero",
      "description": "Large visual impact, title overlay",
      "composition": "Large focal visual (60-70% area), title overlay on visual, dramatic composition"
    },
    {
      "id": "conceptual",
      "description": "Concept visualization, abstract core ideas",
      "composition": "Abstract shapes representing core concepts, information hierarchy, clean zones"
    },
    {
      "id": "typography",
      "description": "Text-focused layout, prominent title",
      "composition": "Title as primary element (40%+ area), minimal supporting visuals, strong hierarchy"
    },
    {
      "id": "metaphor",
      "description": "Visual metaphor, concrete expressing abstract",
      "composition": "Concrete object/scene representing abstract idea, symbolic elements, emotional resonance"
    },
    {
      "id": "scene",
      "description": "Atmospheric scene, narrative feel",
      "composition": "Atmospheric environment, narrative elements, mood-setting lighting and colors"
    },
    {
      "id": "minimal",
      "description": "Minimalist composition, generous whitespace",
      "composition": "Single focal element, generous whitespace (60%+), essential shapes only"
    }
  ],
  "palettes": [
    {
      "id": "warm",
      "tagline": "Friendly, approachable, human-centered",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Warm Orange",
          "hex": "#ed8936"
        },
        {
          "role": "Primary 2",
          "name": "Golden Yellow",
          "hex": "#f6ad55"
        },
        {
          "role": "Primary 3",
          "name": "Terracotta",
          "hex": "#c05621"
        },
        {
          "role": "Background",
          "name": "Cream",
          "hex": "#fffaf0"
        },
        {
          "role": "Background Alt",
          "name": "Soft Peach",
          "hex": "#fed7aa"
        },
        {
          "role": "Accent 1",
          "name": "Deep Brown",
          "hex": "#744210"
        },
        {
          "role": "Accent 2",
          "name": "Soft Red",
          "hex": "#e53e3e"
        }
      ],
      "decorativeHints": [
        "Sun rays, warm lighting effects",
        "Rounded shapes, organic curves",
        "Hearts, smiling faces, friendly icons",
        "Warm gradient overlays"
      ],
      "bestFor": ""
    },
    {
      "id": "cool",
      "tagline": "Technical, professional, precise",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Engineering Blue",
          "hex": "#2563eb"
        },
        {
          "role": "Primary 2",
          "name": "Navy Blue",
          "hex": "#1e3a5f"
        },
        {
          "role": "Primary 3",
          "name": "Cyan",
          "hex": "#06b6d4"
        },
        {
          "role": "Background",
          "name": "Light Gray",
          "hex": "#f8f9fa"
        },
        {
          "role": "Background Alt",
          "name": "Blueprint Off-White",
          "hex": "#faf8f5"
        },
        {
          "role": "Accent 1",
          "name": "Amber",
          "hex": "#f59e0b"
        },
        {
          "role": "Accent 2",
          "name": "Light Blue",
          "hex": "#bfdbfe"
        }
      ],
      "decorativeHints": [
        "Grid lines and alignment guides",
        "Dimension indicators and measurements",
        "Technical schematics and diagrams",
        "Geometric precision elements"
      ],
      "bestFor": ""
    },
    {
      "id": "dark",
      "tagline": "Cinematic, premium, atmospheric",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Electric Purple",
          "hex": "#8b5cf6"
        },
        {
          "role": "Primary 2",
          "name": "Cyan Blue",
          "hex": "#06b6d4"
        },
        {
          "role": "Primary 3",
          "name": "Magenta Pink",
          "hex": "#ec4899"
        },
        {
          "role": "Background",
          "name": "Deep Purple-Black",
          "hex": "#0a0a0a"
        },
        {
          "role": "Background Alt",
          "name": "Rich Navy",
          "hex": "#1a1a2e"
        },
        {
          "role": "Accent 1",
          "name": "Amber",
          "hex": "#f59e0b"
        },
        {
          "role": "Accent 2",
          "name": "Pure White",
          "hex": "#ffffff"
        }
      ],
      "decorativeHints": [
        "Glowing accent elements and neon highlights",
        "Atmospheric fog or particle effects",
        "Silhouettes with backlit edges",
        "Subtle gradient backgrounds"
      ],
      "bestFor": ""
    },
    {
      "id": "earth",
      "tagline": "Natural, organic, grounded",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Forest Green",
          "hex": "#276749"
        },
        {
          "role": "Primary 2",
          "name": "Sage",
          "hex": "#9ae6b4"
        },
        {
          "role": "Primary 3",
          "name": "Earth Brown",
          "hex": "#744210"
        },
        {
          "role": "Background",
          "name": "Sand Beige",
          "hex": "#f5e6d3"
        },
        {
          "role": "Background Alt",
          "name": "Sky Blue",
          "hex": "#e0f2fe"
        },
        {
          "role": "Accent 1",
          "name": "Sunset Orange",
          "hex": "#ed8936"
        },
        {
          "role": "Accent 2",
          "name": "Water Blue",
          "hex": "#63b3ed"
        }
      ],
      "decorativeHints": [
        "Leaves, trees, mountains, natural forms",
        "Sun, clouds, organic flowing lines",
        "Botanical illustrations",
        "Earthy textures and natural patterns"
      ],
      "bestFor": ""
    },
    {
      "id": "elegant",
      "tagline": "Sophisticated, refined, understated luxury",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Soft Coral",
          "hex": "#e8a598"
        },
        {
          "role": "Primary 2",
          "name": "Muted Teal",
          "hex": "#5b8a8a"
        },
        {
          "role": "Primary 3",
          "name": "Dusty Rose",
          "hex": "#d4a5a5"
        },
        {
          "role": "Background",
          "name": "Warm Cream",
          "hex": "#f5f0e6"
        },
        {
          "role": "Background Alt",
          "name": "Soft Beige",
          "hex": "#f0ebe0"
        },
        {
          "role": "Accent 1",
          "name": "Gold",
          "hex": "#c9a962"
        },
        {
          "role": "Accent 2",
          "name": "Copper",
          "hex": "#b87333"
        }
      ],
      "decorativeHints": [
        "Delicate ornamental details",
        "Subtle gradients and soft transitions",
        "Refined geometric patterns",
        "Balanced, symmetrical compositions"
      ],
      "bestFor": ""
    },
    {
      "id": "macaron",
      "tagline": "Soft macaron pastel color blocks on warm cream",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Sky Blue",
          "hex": "#a8d8ea"
        },
        {
          "role": "Primary 2",
          "name": "Mint Green",
          "hex": "#b5e5cf"
        },
        {
          "role": "Primary 3",
          "name": "Lavender",
          "hex": "#d5c6e0"
        },
        {
          "role": "Background",
          "name": "Warm Cream",
          "hex": "#f5f0e8"
        },
        {
          "role": "Background Alt",
          "name": "Peach",
          "hex": "#ffd5c2"
        },
        {
          "role": "Accent 1",
          "name": "Coral Red",
          "hex": "#e8655a"
        },
        {
          "role": "Accent 2",
          "name": "Deep Charcoal",
          "hex": "#2d2d2d"
        }
      ],
      "decorativeHints": [
        "Rounded pastel color blocks",
        "Subtle warm paper grain texture",
        "Soft shadows, no hard edges",
        "Gentle gradient transitions between zones"
      ],
      "bestFor": ""
    },
    {
      "id": "mono",
      "tagline": "Clean, focused, essential",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Pure Black",
          "hex": "#000000"
        },
        {
          "role": "Primary 2",
          "name": "Near Black",
          "hex": "#1f1f1f"
        },
        {
          "role": "Primary 3",
          "name": "Dark Gray",
          "hex": "#374151"
        },
        {
          "role": "Background",
          "name": "White",
          "hex": "#ffffff"
        },
        {
          "role": "Background Alt",
          "name": "Off-White",
          "hex": "#fafafa"
        },
        {
          "role": "Accent 2",
          "name": "Medium Gray",
          "hex": "#9ca3af"
        }
      ],
      "decorativeHints": [
        "Maximum negative space",
        "Thin lines and minimal strokes",
        "Single focal point emphasis",
        "Stark contrast between elements"
      ],
      "bestFor": ""
    },
    {
      "id": "pastel",
      "tagline": "Gentle, whimsical, soft",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Soft Pink",
          "hex": "#ffb6c1"
        },
        {
          "role": "Primary 2",
          "name": "Mint",
          "hex": "#98d8c8"
        },
        {
          "role": "Primary 3",
          "name": "Lavender",
          "hex": "#c8a2c8"
        },
        {
          "role": "Background",
          "name": "White",
          "hex": "#ffffff"
        },
        {
          "role": "Background Alt",
          "name": "Light Cream",
          "hex": "#fff8e7"
        },
        {
          "role": "Accent 1",
          "name": "Butter Yellow",
          "hex": "#fffacd"
        },
        {
          "role": "Accent 2",
          "name": "Sky Blue",
          "hex": "#bee3f8"
        }
      ],
      "decorativeHints": [
        "Cute rounded proportions",
        "Stars, sparkles, flowers, decorative flourishes",
        "Soft shadows and gentle highlights",
        "Storybook-style elements"
      ],
      "bestFor": ""
    },
    {
      "id": "retro",
      "tagline": "Nostalgic, vintage, classic",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Coral Red",
          "hex": "#e07a5f"
        },
        {
          "role": "Primary 2",
          "name": "Mint Green",
          "hex": "#81b29a"
        },
        {
          "role": "Primary 3",
          "name": "Mustard Yellow",
          "hex": "#f2cc8f"
        },
        {
          "role": "Primary 4",
          "name": "Dark Maroon",
          "hex": "#5d3a3a"
        },
        {
          "role": "Background",
          "name": "Cream Off-White",
          "hex": "#f5f0e6"
        },
        {
          "role": "Background Alt",
          "name": "Aged Paper",
          "hex": "#f5e6d3"
        },
        {
          "role": "Accent 1",
          "name": "Burnt Orange",
          "hex": "#d4764a"
        },
        {
          "role": "Accent 2",
          "name": "Rock Blue",
          "hex": "#577590"
        },
        {
          "role": "Accent 3",
          "name": "Vintage Gold",
          "hex": "#c9a227"
        },
        {
          "role": "Accent 4",
          "name": "Faded Teal",
          "hex": "#2f7373"
        }
      ],
      "decorativeHints": [
        "Halftone dots and vintage badges",
        "Aged textures with subtle paper grain",
        "Sunburst/radiating lines for energy",
        "Pill-shaped clouds, small dots and stars",
        "Classic icons and retro motifs"
      ],
      "bestFor": ""
    },
    {
      "id": "duotone",
      "tagline": "Dramatic, cinematic, two-color high contrast",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Burnt Orange",
          "hex": "#e8751a"
        },
        {
          "role": "Primary 2",
          "name": "Deep Teal",
          "hex": "#0a6e6e"
        },
        {
          "role": "Background",
          "name": "Off-Black",
          "hex": "#121212"
        },
        {
          "role": "Background Alt",
          "name": "Dark Charcoal",
          "hex": "#1e1e1e"
        },
        {
          "role": "Accent 1",
          "name": "Warm Cream",
          "hex": "#f5e6d0"
        },
        {
          "role": "Accent 2",
          "name": "Amber Highlight",
          "hex": "#f4a623"
        }
      ],
      "decorativeHints": [
        "Stark two-color separation across entire composition",
        "Halftone transitions between the two colors",
        "Silhouettes in one color against the other",
        "Minimal use of third color (only for small highlights)",
        "High contrast figure-ground relationships"
      ],
      "bestFor": "",
      "pairs": [
        {
          "name": "Orange + Teal",
          "a": "#e8751a",
          "b": "#0a6e6e",
          "feel": "Cinematic, action"
        },
        {
          "name": "Red + Cream",
          "a": "#c0392b",
          "b": "#f5e6d0",
          "feel": "Bold, classic"
        },
        {
          "name": "Blue + Gold",
          "a": "#1a3a5c",
          "b": "#d4a843",
          "feel": "Prestigious, premium"
        },
        {
          "name": "Purple + Green",
          "a": "#6b3fa0",
          "b": "#2ecc71",
          "feel": "Futuristic, contrast"
        },
        {
          "name": "Magenta + Cyan",
          "a": "#c2185b",
          "b": "#00bcd4",
          "feel": "Vibrant, pop"
        },
        {
          "name": "Crimson + Navy",
          "a": "#dc143c",
          "b": "#0d1b2a",
          "feel": "Dramatic, noir"
        }
      ]
    },
    {
      "id": "vivid",
      "tagline": "Energetic, bold, attention-grabbing",
      "colors": [
        {
          "role": "Primary 1",
          "name": "Bright Red",
          "hex": "#ef4444"
        },
        {
          "role": "Primary 2",
          "name": "Neon Green",
          "hex": "#22c55e"
        },
        {
          "role": "Primary 3",
          "name": "Electric Blue",
          "hex": "#3b82f6"
        },
        {
          "role": "Background",
          "name": "Light Blue",
          "hex": "#eff6ff"
        },
        {
          "role": "Background Alt",
          "name": "Soft Lavender",
          "hex": "#f5f3ff"
        },
        {
          "role": "Accent 1",
          "name": "Bright Orange",
          "hex": "#fb923c"
        },
        {
          "role": "Accent 2",
          "name": "Vivid Yellow",
          "hex": "#facc15"
        }
      ],
      "decorativeHints": [
        "Dynamic diagonal lines and angles",
        "Bold geometric shapes and color blocks",
        "Dramatic lighting effects",
        "High-energy visual compositions"
      ],
      "bestFor": ""
    }
  ],
  "renderings": [
    {
      "id": "flat-vector",
      "tagline": "Clean, modern, geometric illustration",
      "lines": [
        "Clean outlines with uniform stroke weight",
        "Closed shapes (coloring-book style)",
        "Rounded line endings, avoid sharp corners",
        "Consistent stroke width throughout"
      ],
      "texture": [
        "None: smooth, flat color fills only",
        "No gradients, shadows, or noise",
        "Solid color blocks"
      ],
      "depth": [
        "Flat: no shadows, no perspective",
        "2D layering with overlap for depth illusion",
        "Optional 2.5D isometric layering (front/back occlusion, no atmospheric perspective)",
        "No 3D effects or bevels"
      ],
      "elements": [
        "Geometric icons and simple shapes",
        "Bold outlined objects with clean fills",
        "Geometric simplification: complex objects → basic shapes (trees → lollipop/triangle, buildings → rectangles)",
        "\"Toy model\" aesthetic: cute, rounded proportions",
        "Decorative: dots, lines, sunbursts, pill-shaped clouds, small stars",
        "Isolated elements on clean backgrounds"
      ]
    },
    {
      "id": "pixel",
      "tagline": "Retro 8-bit, nostalgic, chunky",
      "lines": [
        "Pixel grid alignment, no anti-aliasing",
        "Staircase edges on diagonals",
        "Single-pixel or double-pixel outlines",
        "Blocky, angular forms"
      ],
      "texture": [
        "Dithering patterns for gradients",
        "No smooth transitions",
        "Cross-hatching with pixel precision",
        "Limited 16-32 color palette per scene"
      ],
      "depth": [
        "None: flat pixel planes only",
        "Parallax layering (foreground/background)",
        "No perspective or 3D effects"
      ],
      "elements": [
        "8-bit sprites and chunky shapes",
        "Simple iconography: stars, hearts, arrows",
        "Text bubbles with pixel borders",
        "Progress bars with chunky segments",
        "Retro gaming UI elements"
      ]
    },
    {
      "id": "digital",
      "tagline": "Polished, precise, modern",
      "lines": [
        "Clean, precise, computer-perfect edges",
        "Consistent stroke weights",
        "Sharp corners where appropriate",
        "Anti-aliased smooth rendering"
      ],
      "texture": [
        "Smooth surfaces with no visible texture",
        "Subtle gradients permitted (soft, controlled)",
        "Frosted glass and blur effects",
        "Clean shadows with consistent direction"
      ],
      "depth": [
        "Subtle gradients and soft drop shadows",
        "Layered card-based layouts",
        "Light 3D effects (subtle, not realistic)",
        "Material Design-inspired elevation"
      ],
      "elements": [
        "Polished icons and UI components",
        "Data visualizations: charts, graphs, metrics",
        "Card layouts and structured grids",
        "Tag chips, progress bars, status indicators",
        "Clean geometric shapes"
      ]
    },
    {
      "id": "hand-drawn",
      "tagline": "Sketchy, organic, personal",
      "lines": [
        "Sketchy, organic, slightly imperfect strokes",
        "Variable line weight (thicker at pressure points)",
        "Wavy connectors and arrows",
        "Natural hand tremor visible"
      ],
      "texture": [
        "Paper grain and subtle surface texture",
        "Pencil/pen/marker texture on strokes",
        "Casual fills with visible brush direction"
      ],
      "depth": [
        "Minimal: light hand-drawn shadows or hatching",
        "No realistic depth or perspective",
        "Simple layering with overlap"
      ],
      "elements": [
        "Doodles, organic shapes, hand-lettered labels",
        "Conceptual icons with sketchy quality",
        "Connection lines with hand-drawn wavy feel",
        "Stars, arrows, underlines, circles, checkmarks",
        "Stick figures and simple characters"
      ]
    },
    {
      "id": "painterly",
      "tagline": "Soft, artistic, expressive",
      "lines": [
        "Soft brush strokes with variable opacity",
        "No hard outlines; edges defined by color transitions",
        "Organic flowing strokes with natural blending"
      ],
      "texture": [
        "Visible paint or watercolor wash textures",
        "Color bleeds and wet-on-wet effects",
        "Paper texture showing through transparent areas",
        "Brush stroke patterns visible"
      ],
      "depth": [
        "Soft edges with natural color blending",
        "Atmospheric depth through color fading",
        "Layered washes creating depth illusion"
      ],
      "elements": [
        "Watercolor washes as backgrounds",
        "Natural elements: leaves, flowers, organic forms",
        "Soft gradients and color transitions",
        "Splatter and drip effects as accents",
        "Botanical and environmental motifs"
      ]
    },
    {
      "id": "chalk",
      "tagline": "Educational, authentic, classroom",
      "lines": [
        "Imperfect chalk strokes with variable pressure",
        "Visible chalk texture and grain",
        "Slightly wobbly, hand-drawn quality",
        "Thick strokes for emphasis, thin for details"
      ],
      "texture": [
        "Chalk dust effects around text and elements",
        "Board surface (dark, slightly worn)",
        "Eraser smudges and residue",
        "Grainy chalk quality on all elements"
      ],
      "depth": [
        "None: flat chalk drawings on board surface",
        "Layering through erasure and redrawing",
        "No shadows or perspective"
      ],
      "elements": [
        "Chalk doodles: stars, arrows, underlines",
        "Mathematical formulas and diagrams",
        "Stick figures and simple icons",
        "Connection lines with chalk feel",
        "Checkmarks, circles, boxes for lists",
        "Wooden frame border optional"
      ]
    },
    {
      "id": "screen-print",
      "tagline": "Bold, limited-color poster art with print texture",
      "lines": [
        "Clean, sharp edges between color blocks",
        "No outlines — shapes defined by color boundaries",
        "Stencil-cut quality, bold silhouettes",
        "Geometric shapes with precise registration"
      ],
      "texture": [
        "Halftone dot patterns within color fills",
        "Slight color layer misregistration (offset between print layers)",
        "Paper grain texture beneath colors",
        "Risograph / screen print imperfections (ink spread, dot gain)"
      ],
      "depth": [
        "Flat color planes layered front to back",
        "Depth through silhouette overlap and color layering",
        "No gradients — tonal variation via halftone density",
        "Negative space as active compositional element"
      ],
      "elements": [
        "Bold silhouettes and symbolic shapes",
        "Geometric framing (circles, arches, triangles)",
        "Figure-ground inversion (negative space forms secondary image)",
        "Limited icon vocabulary: key props, symbolic objects",
        "Typography integrated as design element, not overlay",
        "Vintage poster border treatments"
      ]
    }
  ],
  "textLevels": [
    {
      "id": "none",
      "area": "85% visual area"
    },
    {
      "id": "title-only",
      "area": "85% visual area"
    },
    {
      "id": "title-subtitle",
      "area": "75% visual area"
    },
    {
      "id": "text-rich",
      "area": "60% visual area"
    }
  ],
  "moods": [
    {
      "id": "subtle",
      "application": "Use low contrast, muted colors, light visual weight, calm aesthetic"
    },
    {
      "id": "balanced",
      "application": "Use medium contrast, normal saturation, balanced visual weight"
    },
    {
      "id": "bold",
      "application": "Use high contrast, vivid saturated colors, heavy visual weight, dynamic energy"
    }
  ]
}
"##;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BaoyuCatalogDoc {
    types: Vec<BaoyuType>,
    palettes: Vec<BaoyuPalette>,
    renderings: Vec<BaoyuRendering>,
    text_levels: Vec<BaoyuTextLevel>,
    moods: Vec<BaoyuMood>,
}

fn baoyu_catalog() -> &'static BaoyuCatalogDoc {
    static CATALOG: OnceLock<BaoyuCatalogDoc> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(BAOYU_COMPOSE_JSON).expect("内置维度构图数据必须可解析")
    })
}

pub fn baoyu_types() -> &'static [BaoyuType] {
    &baoyu_catalog().types
}

pub fn baoyu_palettes() -> &'static [BaoyuPalette] {
    &baoyu_catalog().palettes
}

pub fn baoyu_renderings() -> &'static [BaoyuRendering] {
    &baoyu_catalog().renderings
}

pub fn baoyu_text_levels() -> &'static [BaoyuTextLevel] {
    &baoyu_catalog().text_levels
}

pub fn baoyu_moods() -> &'static [BaoyuMood] {
    &baoyu_catalog().moods
}

/// 默认选择（照 BAOYU_DEFAULT_SELECTION）：隐喻象征 + 暖色 + 扁平矢量 + 仅标题 + 均衡。
pub fn default_baoyu_selection() -> BaoyuSelection {
    BaoyuSelection {
        kind: "metaphor".to_string(),
        palette: "warm".to_string(),
        rendering: "flat-vector".to_string(),
        text: "title-only".to_string(),
        mood: "balanced".to_string(),
        title: String::new(),
    }
}

// compose 里那几条固定长句抽成常量：它们是提示词的骨架，测试要逐字对得上。
const BAOYU_LAYOUT_RULE: &str = "- Layout: generous whitespace (40-60% breathing room); one dominant focal point with 1-2 supporting elements plus decorative accents; main visual centered or slightly left, reserving the right side for the title when included.";
const BAOYU_COLOR_CONSTRAINT: &str = "- Color constraint: Color values (#hex) and color names are rendering guidance only — do NOT display color names, hex codes, or palette labels as visible text in the image.";
const BAOYU_PRINCIPLE_WHITESPACE: &str =
    "- Ample whitespace, highlight the core message, avoid cluttered layouts.";
const BAOYU_PRINCIPLE_SILHOUETTE: &str =
    "- Simplified silhouettes for any characters — no realistic human faces or bodies.";
const BAOYU_PRINCIPLE_ICONS: &str =
    "- Icon-based vocabulary: represent concepts with simple, recognizable icons.";

/// 把五个维度拼成一段 generate_image 可直接吃的提示词（照 composeBaoyuPrompt）。
///
/// ★ 为什么要抛错而不是回落到默认值：用户选的是「双色调」，却收到一张暖色的图，
///   比收到一条明确的失败更难排查。宁可让界面红着脸报错。
pub fn compose_baoyu_prompt(selection: &BaoyuSelection) -> Result<String, BaoyuComposeError> {
    let chosen_type = baoyu_types().iter().find(|item| item.id == selection.kind);
    let chosen_palette = baoyu_palettes()
        .iter()
        .find(|item| item.id == selection.palette);
    let chosen_rendering = baoyu_renderings()
        .iter()
        .find(|item| item.id == selection.rendering);
    let chosen_text = baoyu_text_levels()
        .iter()
        .find(|item| item.id == selection.text);
    let chosen_mood = baoyu_moods().iter().find(|item| item.id == selection.mood);
    let (
        Some(chosen_type),
        Some(chosen_palette),
        Some(chosen_rendering),
        Some(chosen_text),
        Some(chosen_mood),
    ) = (
        chosen_type,
        chosen_palette,
        chosen_rendering,
        chosen_text,
        chosen_mood,
    )
    else {
        return Err(BaoyuComposeError::InvalidSelection);
    };

    let title = selection.title.trim();
    // 只要出文字就必须有标题：档位说了「有标题」，却给空串，模型只好自己编一个。
    if selection.text != "none" && title.is_empty() {
        return Err(BaoyuComposeError::TitleRequired);
    }

    let swatch = |colors: &[&BaoyuPaletteColor]| -> String {
        colors
            .iter()
            .map(|color| format!("{} {}", color.name, color.hex))
            .collect::<Vec<String>>()
            .join(", ")
    };
    let by_role = |prefix: &str| -> Vec<&BaoyuPaletteColor> {
        chosen_palette
            .colors
            .iter()
            .filter(|color| color.role.starts_with(prefix))
            .collect()
    };

    let text_elements = if selection.text == "none" {
        "No text elements; the full area stays visual.".to_string()
    } else {
        let mut lines = vec![format!("Title: \"{title}\"")];
        if matches!(selection.text.as_str(), "title-subtitle" | "text-rich") {
            lines.push("Subtitle: derive one short supporting line from the title".to_string());
        }
        if selection.text == "text-rich" {
            lines.push("Tags: derive 2-3 keyword badges from the title".to_string());
        }
        lines.join("\n")
    };

    let pair_note = match &chosen_palette.pairs {
        None => String::new(),
        Some(pairs) => format!(
            "\n- Duotone pair: pick ONE dominant two-color pair from {}",
            pairs
                .iter()
                .map(|pair| format!("{} ({} + {})", pair.name, pair.a, pair.b))
                .collect::<Vec<String>>()
                .join("; ")
        ),
    };

    let lines: Vec<String> = vec![
        "Cover image.".to_string(),
        String::new(),
        "# Visual Design".to_string(),
        format!("- Type: {} — {}", chosen_type.id, chosen_type.composition),
        format!(
            "- Palette: {} ({})",
            chosen_palette.id, chosen_palette.tagline
        ),
        format!(
            "- Rendering: {} — {}",
            chosen_rendering.id, chosen_rendering.tagline
        ),
        format!("- Text level: {} ({})", chosen_text.id, chosen_text.area),
        format!("- Mood: {} — {}", chosen_mood.id, chosen_mood.application),
        String::new(),
        "# Text Elements".to_string(),
        text_elements,
        String::new(),
        "# Composition".to_string(),
        format!("- Type composition: {}", chosen_type.composition),
        BAOYU_LAYOUT_RULE.to_string(),
        format!(
            "- Decorative: {}",
            chosen_palette.decorative_hints.join("; ")
        ),
        String::new(),
        "# Color Scheme".to_string(),
        format!("- Primary: {}", swatch(&by_role("Primary"))),
        format!("- Background: {}", swatch(&by_role("Background"))),
        format!("- Accent: {}{}", swatch(&by_role("Accent")), pair_note),
        format!("- Mood adjustment: {}", chosen_mood.application),
        BAOYU_COLOR_CONSTRAINT.to_string(),
        String::new(),
        format!("# Rendering Notes ({})", chosen_rendering.id),
        format!("- Lines: {}", chosen_rendering.lines.join("; ")),
        format!("- Texture: {}", chosen_rendering.texture.join("; ")),
        format!("- Depth: {}", chosen_rendering.depth.join("; ")),
        format!("- Elements: {}", chosen_rendering.elements.join("; ")),
        String::new(),
        "# Core Principles".to_string(),
        BAOYU_PRINCIPLE_WHITESPACE.to_string(),
        BAOYU_PRINCIPLE_SILHOUETTE.to_string(),
        BAOYU_PRINCIPLE_ICONS.to_string(),
    ];
    Ok(lines.join("\n"))
}

/// 随机换一套维度，标题保留（照 randomBaoyuSelection）。
///
/// ★ 为什么自己写个小 PRNG：本 crate 没有 rand 依赖，而这条路径要的只是
///   「每次点都不一样、且落在目录内」，不需要密码学质量。种子取自系统时间。
pub fn random_baoyu_selection(current: &BaoyuSelection) -> BaoyuSelection {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    random_baoyu_selection_with_seed(current, seed)
}

/// 带种子的版本：让测试能钉住结果，也让上层在需要时复现同一套随机。
pub fn random_baoyu_selection_with_seed(current: &BaoyuSelection, seed: u64) -> BaoyuSelection {
    let mut state = seed;
    BaoyuSelection {
        kind: pick(baoyu_types(), &mut state).id.clone(),
        palette: pick(baoyu_palettes(), &mut state).id.clone(),
        rendering: pick(baoyu_renderings(), &mut state).id.clone(),
        text: pick(baoyu_text_levels(), &mut state).id.clone(),
        mood: pick(baoyu_moods(), &mut state).id.clone(),
        title: current.title.clone(),
    }
}

fn pick<'a, T>(items: &'a [T], state: &mut u64) -> &'a T {
    assert!(!items.is_empty(), "维度目录不能为空");
    let index = (splitmix64(state) % items.len() as u64) as usize;
    &items[index]
}

/// splitmix64：小而分布够均匀，够这条「换一套试试」的路径用。
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 维度选项的中文标签（照 BAOYU_LABELS_ZH）。
///
/// ★ 查不到就原样返回 id：界面宁可显示英文 id，也不要显示空白 ——
///   空白会被当成按钮坏了（同 ratio_labels 的回落约定）。
pub fn baoyu_label_zh<'a>(id: &'a str) -> &'a str {
    match BAOYU_LABELS_ZH.iter().find(|(key, _)| *key == id) {
        Some((_, label)) => *label,
        None => id,
    }
}

/// 一行一条（选项 id, 中文标签），顺序照 baoyu-compose.ts:67-73。
/// 用表而不是 match：TS 那边就是一张表，两边并排对照时逐条能对上。
const BAOYU_LABELS_ZH: &[(&str, &str)] = &[
    ("hero", "主视觉大图"),
    ("conceptual", "概念抽象"),
    ("typography", "文字主导"),
    ("metaphor", "隐喻象征"),
    ("scene", "氛围场景"),
    ("minimal", "极简留白"),
    ("warm", "暖色"),
    ("cool", "冷色"),
    ("dark", "暗色"),
    ("earth", "大地色"),
    ("elegant", "优雅"),
    ("macaron", "马卡龙"),
    ("mono", "单色"),
    ("pastel", "粉彩"),
    ("retro", "复古"),
    ("duotone", "双色调"),
    ("vivid", "高饱和"),
    ("flat-vector", "扁平矢量"),
    ("pixel", "像素风"),
    ("digital", "数字插画"),
    ("hand-drawn", "手绘"),
    ("painterly", "绘画感"),
    ("chalk", "粉笔"),
    ("screen-print", "丝网印刷"),
    ("none", "无文字"),
    ("title-only", "仅标题"),
    ("title-subtitle", "标题+副标题"),
    ("text-rich", "丰富文字"),
    ("subtle", "含蓄"),
    ("balanced", "均衡"),
    ("bold", "强烈"),
];

// ─────────────────────────── 六、测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 这三段黄金提示词是用真 TS 跑出来的（node --experimental-strip-types 直接跑 baoyu-compose.ts），
    // 不是手抄的 —— 拼装格式一旦漂了，这里逐字报出来。
    const GOLDEN_METAPHOR_WARM: &[&str] = &[
        "Cover image.",
        "",
        "# Visual Design",
        "- Type: metaphor — Concrete object/scene representing abstract idea, symbolic elements, emotional resonance",
        "- Palette: warm (Friendly, approachable, human-centered)",
        "- Rendering: flat-vector — Clean, modern, geometric illustration",
        "- Text level: title-only (85% visual area)",
        "- Mood: balanced — Use medium contrast, normal saturation, balanced visual weight",
        "",
        "# Text Elements",
        "Title: \"Morning Light\"",
        "",
        "# Composition",
        "- Type composition: Concrete object/scene representing abstract idea, symbolic elements, emotional resonance",
        "- Layout: generous whitespace (40-60% breathing room); one dominant focal point with 1-2 supporting elements plus decorative accents; main visual centered or slightly left, reserving the right side for the title when included.",
        "- Decorative: Sun rays, warm lighting effects; Rounded shapes, organic curves; Hearts, smiling faces, friendly icons; Warm gradient overlays",
        "",
        "# Color Scheme",
        "- Primary: Warm Orange #ed8936, Golden Yellow #f6ad55, Terracotta #c05621",
        "- Background: Cream #fffaf0, Soft Peach #fed7aa",
        "- Accent: Deep Brown #744210, Soft Red #e53e3e",
        "- Mood adjustment: Use medium contrast, normal saturation, balanced visual weight",
        "- Color constraint: Color values (#hex) and color names are rendering guidance only — do NOT display color names, hex codes, or palette labels as visible text in the image.",
        "",
        "# Rendering Notes (flat-vector)",
        "- Lines: Clean outlines with uniform stroke weight; Closed shapes (coloring-book style); Rounded line endings, avoid sharp corners; Consistent stroke width throughout",
        "- Texture: None: smooth, flat color fills only; No gradients, shadows, or noise; Solid color blocks",
        "- Depth: Flat: no shadows, no perspective; 2D layering with overlap for depth illusion; Optional 2.5D isometric layering (front/back occlusion, no atmospheric perspective); No 3D effects or bevels",
        "- Elements: Geometric icons and simple shapes; Bold outlined objects with clean fills; Geometric simplification: complex objects → basic shapes (trees → lollipop/triangle, buildings → rectangles); \"Toy model\" aesthetic: cute, rounded proportions; Decorative: dots, lines, sunbursts, pill-shaped clouds, small stars; Isolated elements on clean backgrounds",
        "",
        "# Core Principles",
        "- Ample whitespace, highlight the core message, avoid cluttered layouts.",
        "- Simplified silhouettes for any characters — no realistic human faces or bodies.",
        "- Icon-based vocabulary: represent concepts with simple, recognizable icons.",
    ];

    const GOLDEN_HERO_DUOTONE: &[&str] = &[
        "Cover image.",
        "",
        "# Visual Design",
        "- Type: hero — Large focal visual (60-70% area), title overlay on visual, dramatic composition",
        "- Palette: duotone (Dramatic, cinematic, two-color high contrast)",
        "- Rendering: pixel — Retro 8-bit, nostalgic, chunky",
        "- Text level: text-rich (60% visual area)",
        "- Mood: bold — Use high contrast, vivid saturated colors, heavy visual weight, dynamic energy",
        "",
        "# Text Elements",
        "Title: \"Retro Arcade\"",
        "Subtitle: derive one short supporting line from the title",
        "Tags: derive 2-3 keyword badges from the title",
        "",
        "# Composition",
        "- Type composition: Large focal visual (60-70% area), title overlay on visual, dramatic composition",
        "- Layout: generous whitespace (40-60% breathing room); one dominant focal point with 1-2 supporting elements plus decorative accents; main visual centered or slightly left, reserving the right side for the title when included.",
        "- Decorative: Stark two-color separation across entire composition; Halftone transitions between the two colors; Silhouettes in one color against the other; Minimal use of third color (only for small highlights); High contrast figure-ground relationships",
        "",
        "# Color Scheme",
        "- Primary: Burnt Orange #e8751a, Deep Teal #0a6e6e",
        "- Background: Off-Black #121212, Dark Charcoal #1e1e1e",
        "- Accent: Warm Cream #f5e6d0, Amber Highlight #f4a623",
        "- Duotone pair: pick ONE dominant two-color pair from Orange + Teal (#e8751a + #0a6e6e); Red + Cream (#c0392b + #f5e6d0); Blue + Gold (#1a3a5c + #d4a843); Purple + Green (#6b3fa0 + #2ecc71); Magenta + Cyan (#c2185b + #00bcd4); Crimson + Navy (#dc143c + #0d1b2a)",
        "- Mood adjustment: Use high contrast, vivid saturated colors, heavy visual weight, dynamic energy",
        "- Color constraint: Color values (#hex) and color names are rendering guidance only — do NOT display color names, hex codes, or palette labels as visible text in the image.",
        "",
        "# Rendering Notes (pixel)",
        "- Lines: Pixel grid alignment, no anti-aliasing; Staircase edges on diagonals; Single-pixel or double-pixel outlines; Blocky, angular forms",
        "- Texture: Dithering patterns for gradients; No smooth transitions; Cross-hatching with pixel precision; Limited 16-32 color palette per scene",
        "- Depth: None: flat pixel planes only; Parallax layering (foreground/background); No perspective or 3D effects",
        "- Elements: 8-bit sprites and chunky shapes; Simple iconography: stars, hearts, arrows; Text bubbles with pixel borders; Progress bars with chunky segments; Retro gaming UI elements",
        "",
        "# Core Principles",
        "- Ample whitespace, highlight the core message, avoid cluttered layouts.",
        "- Simplified silhouettes for any characters — no realistic human faces or bodies.",
        "- Icon-based vocabulary: represent concepts with simple, recognizable icons.",
    ];

    const GOLDEN_MINIMAL_NONE: &[&str] = &[
        "Cover image.",
        "",
        "# Visual Design",
        "- Type: minimal — Single focal element, generous whitespace (60%+), essential shapes only",
        "- Palette: mono (Clean, focused, essential)",
        "- Rendering: chalk — Educational, authentic, classroom",
        "- Text level: none (85% visual area)",
        "- Mood: subtle — Use low contrast, muted colors, light visual weight, calm aesthetic",
        "",
        "# Text Elements",
        "No text elements; the full area stays visual.",
        "",
        "# Composition",
        "- Type composition: Single focal element, generous whitespace (60%+), essential shapes only",
        "- Layout: generous whitespace (40-60% breathing room); one dominant focal point with 1-2 supporting elements plus decorative accents; main visual centered or slightly left, reserving the right side for the title when included.",
        "- Decorative: Maximum negative space; Thin lines and minimal strokes; Single focal point emphasis; Stark contrast between elements",
        "",
        "# Color Scheme",
        "- Primary: Pure Black #000000, Near Black #1f1f1f, Dark Gray #374151",
        "- Background: White #ffffff, Off-White #fafafa",
        "- Accent: Medium Gray #9ca3af",
        "- Mood adjustment: Use low contrast, muted colors, light visual weight, calm aesthetic",
        "- Color constraint: Color values (#hex) and color names are rendering guidance only — do NOT display color names, hex codes, or palette labels as visible text in the image.",
        "",
        "# Rendering Notes (chalk)",
        "- Lines: Imperfect chalk strokes with variable pressure; Visible chalk texture and grain; Slightly wobbly, hand-drawn quality; Thick strokes for emphasis, thin for details",
        "- Texture: Chalk dust effects around text and elements; Board surface (dark, slightly worn); Eraser smudges and residue; Grainy chalk quality on all elements",
        "- Depth: None: flat chalk drawings on board surface; Layering through erasure and redrawing; No shadows or perspective",
        "- Elements: Chalk doodles: stars, arrows, underlines; Mathematical formulas and diagrams; Stick figures and simple icons; Connection lines with chalk feel; Checkmarks, circles, boxes for lists; Wooden frame border optional",
        "",
        "# Core Principles",
        "- Ample whitespace, highlight the core message, avoid cluttered layouts.",
        "- Simplified silhouettes for any characters — no realistic human faces or bodies.",
        "- Icon-based vocabulary: represent concepts with simple, recognizable icons.",
    ];

    fn selection(
        kind: &str,
        palette: &str,
        rendering: &str,
        text: &str,
        mood: &str,
        title: &str,
    ) -> BaoyuSelection {
        BaoyuSelection {
            kind: kind.to_string(),
            palette: palette.to_string(),
            rendering: rendering.to_string(),
            text: text.to_string(),
            mood: mood.to_string(),
            title: title.to_string(),
        }
    }

    #[test]
    fn embedded_compose_catalog_matches_the_upstream_counts() {
        assert_eq!(baoyu_types().len(), 6);
        assert_eq!(baoyu_palettes().len(), 11);
        assert_eq!(baoyu_renderings().len(), 7);
        assert_eq!(baoyu_text_levels().len(), 4);
        assert_eq!(baoyu_moods().len(), 3);
    }

    #[test]
    fn compose_matches_the_upstream_prompt_for_the_default_dimensions() {
        let composed = compose_baoyu_prompt(&selection(
            "metaphor",
            "warm",
            "flat-vector",
            "title-only",
            "balanced",
            "Morning Light",
        ))
        .unwrap();
        assert_eq!(composed, GOLDEN_METAPHOR_WARM.join("\n"));
    }

    #[test]
    fn compose_adds_the_duotone_pair_note_and_the_rich_text_lines() {
        let composed = compose_baoyu_prompt(&selection(
            "hero",
            "duotone",
            "pixel",
            "text-rich",
            "bold",
            "Retro Arcade",
        ))
        .unwrap();
        assert_eq!(composed, GOLDEN_HERO_DUOTONE.join("\n"));
    }

    #[test]
    fn compose_allows_an_empty_title_when_the_text_level_is_none() {
        let composed =
            compose_baoyu_prompt(&selection("minimal", "mono", "chalk", "none", "subtle", ""))
                .unwrap();
        assert_eq!(composed, GOLDEN_MINIMAL_NONE.join("\n"));
    }

    #[test]
    fn compose_requires_a_title_unless_the_text_level_is_none() {
        let mut blank = default_baoyu_selection();
        blank.title = "   ".to_string();
        assert_eq!(
            compose_baoyu_prompt(&blank).unwrap_err(),
            BaoyuComposeError::TitleRequired
        );
        // 同一套维度，档位换成 none 就该放行
        let mut no_text = default_baoyu_selection();
        no_text.text = "none".to_string();
        assert!(compose_baoyu_prompt(&no_text).is_ok());
    }

    #[test]
    fn compose_rejects_unknown_ids_in_every_dimension() {
        fn assert_invalid(mutate: impl Fn(&mut BaoyuSelection)) {
            let mut candidate = default_baoyu_selection();
            candidate.title = "Title".to_string();
            mutate(&mut candidate);
            assert_eq!(
                compose_baoyu_prompt(&candidate).unwrap_err(),
                BaoyuComposeError::InvalidSelection
            );
        }
        assert_invalid(|s| s.kind = "not-a-type".to_string());
        assert_invalid(|s| s.palette = "neon".to_string());
        assert_invalid(|s| s.rendering = "oil".to_string());
        assert_invalid(|s| s.text = "all-text".to_string());
        assert_invalid(|s| s.mood = "chaotic".to_string());
    }

    #[test]
    fn random_selection_keeps_the_title_and_stays_inside_the_catalog() {
        let start = selection(
            "metaphor",
            "warm",
            "flat-vector",
            "title-only",
            "balanced",
            "Keep Me",
        );
        for seed in 0..64u64 {
            let picked = random_baoyu_selection_with_seed(&start, seed);
            assert_eq!(picked.title, "Keep Me");
            assert!(baoyu_types().iter().any(|item| item.id == picked.kind));
            assert!(
                baoyu_palettes()
                    .iter()
                    .any(|item| item.id == picked.palette)
            );
            assert!(
                baoyu_renderings()
                    .iter()
                    .any(|item| item.id == picked.rendering)
            );
            assert!(
                baoyu_text_levels()
                    .iter()
                    .any(|item| item.id == picked.text)
            );
            assert!(baoyu_moods().iter().any(|item| item.id == picked.mood));
        }
    }

    /// 标签表的漏项会让界面显示成 id（不算崩，但一眼就是没做完）。
    /// 上游一加选项，这条会先响。
    #[test]
    fn every_dimension_id_has_a_chinese_label() {
        let ids = baoyu_types()
            .iter()
            .map(|item| item.id.as_str())
            .chain(baoyu_palettes().iter().map(|item| item.id.as_str()))
            .chain(baoyu_renderings().iter().map(|item| item.id.as_str()))
            .chain(baoyu_text_levels().iter().map(|item| item.id.as_str()))
            .chain(baoyu_moods().iter().map(|item| item.id.as_str()));
        for id in ids {
            assert_ne!(baoyu_label_zh(id), id, "缺少中文标签：{id}");
        }
    }

    #[test]
    fn the_bundled_catalog_carries_both_pinned_sources() {
        let catalog = bundled_catalog();
        assert_eq!(catalog.schema_version, INSPIRATION_SCHEMA_VERSION);
        assert_eq!(catalog.sources.len(), 2);
        assert_eq!(catalog.sources[0].id, INSPIRATION_SOURCE_ID);
        assert_eq!(catalog.sources[0].version, INSPIRATION_SOURCE_VERSION);
        assert_eq!(catalog.sources[1].id, HANDDRAW_SOURCE_ID);
        assert_eq!(
            catalog.sources[1].image_revision.as_deref(),
            Some(HANDDRAW_IMAGE_REVISION)
        );
        assert!(
            catalog
                .sources
                .iter()
                .all(|source| !source.cases.is_empty())
        );
    }

    #[test]
    fn the_public_catalog_never_exposes_image_paths() {
        let encoded = public_inspiration_catalog(bundled_catalog()).to_string();
        assert!(!encoded.contains("imagePath"));
        assert!(!encoded.contains("/images/"));
        assert!(!encoded.contains("image_path"));
        assert!(encoded.contains("\"schemaVersion\":"));
        assert!(encoded.contains("\"cases\""));
    }

    #[test]
    fn a_snapshot_with_no_cases_or_too_many_is_rejected() {
        let empty = json!({ "cases": [] });
        assert_eq!(
            parse_inspiration_snapshot(&empty, None, None).unwrap_err(),
            InspirationError::InvalidCaseCount
        );
        let too_many: Vec<Value> = (0..=MAX_INSPIRATION_CASES)
            .map(|index| {
                json!({
                    "id": format!("case-{index}"),
                    "title": "t",
                    "prompt": "p",
                    "image": "/images/case.png",
                })
            })
            .collect();
        assert_eq!(
            parse_inspiration_snapshot(&json!({ "cases": too_many }), None, None).unwrap_err(),
            InspirationError::InvalidCaseCount
        );
    }

    #[test]
    fn entries_with_unsafe_image_paths_or_duplicate_ids_are_dropped() {
        let snapshot = json!({ "cases": [
            { "id": "ok-1", "title": "One", "prompt": "P1", "image": "/images/one.png" },
            { "id": "ok-1", "title": "Dup", "prompt": "P2", "image": "/images/two.png" },
            { "id": "bad-host", "title": "Two", "prompt": "P3", "image": "https://evil.invalid/x.png" },
            { "id": "traversal", "title": "Three", "prompt": "P4", "image": "/images/../../etc/passwd.png" },
            { "id": "bad-ext", "title": "Four", "prompt": "P5", "image": "/images/x.svg" },
            { "id": "no-prompt", "title": "Five", "prompt": "", "image": "/images/five.png" },
            { "id": "no-title", "title": "", "prompt": "P6", "image": "/images/six.png" }
        ]});
        let catalog = parse_inspiration_snapshot(&snapshot, None, None).unwrap();
        let cases = &catalog.sources[0].cases;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].id, "ok-1");
        assert_eq!(cases[0].title, "One");
    }

    #[test]
    fn long_text_is_truncated_and_tags_are_deduped() {
        let long_title = "字".repeat(300);
        let snapshot = json!({ "cases": [{
            "id": "case-1",
            "title": long_title,
            "prompt": "short prompt",
            "image": "/images/a.png",
            "styles": ["扁平", "扁平", " 绘画 ", "", 7],
            "scenes": ["清晨"]
        }]});
        let catalog = parse_inspiration_snapshot(&snapshot, None, None).unwrap();
        let case = &catalog.sources[0].cases[0];
        assert_eq!(case.title.chars().count(), 240);
        // 没给 promptPreview 就取提示词前 280 字
        assert_eq!(case.prompt_preview, "short prompt");
        // 没给 imageAlt 就回落到标题
        assert_eq!(case.image_alt, case.title);
        assert_eq!(case.styles, vec!["扁平".to_string(), "绘画".to_string()]);
        assert_eq!(case.scenes, vec!["清晨".to_string()]);
        assert_eq!(case.category, "Other Use Cases");
    }

    #[test]
    fn only_http_urls_survive_snapshot_parsing() {
        let snapshot = json!({
            "repository": "javascript:alert(1)",
            "cases": [{
                "id": "case-1",
                "title": "T",
                "prompt": "P",
                "image": "/images/a.png",
                "sourceUrl": "javascript:alert(1)",
                "githubUrl": "https://github.com/example/case"
            }]
        });
        let catalog =
            parse_inspiration_snapshot(&snapshot, Some("abcdef"), Some("2026-01-01T00:00:00Z"))
                .unwrap();
        let source = &catalog.sources[0];
        // 坏来源 URL 必须回落到钉住的仓库，而不是把 javascript: 带出去
        assert_eq!(source.repository, INSPIRATION_SOURCE_REPOSITORY);
        assert_eq!(source.version, "abcdef");
        assert_eq!(source.updated_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(source.cases[0].source_url, None);
        assert_eq!(
            source.cases[0].github_url.as_deref(),
            Some("https://github.com/example/case")
        );
    }

    #[test]
    fn search_matches_title_prompt_and_tags_case_insensitively() {
        let request = InspirationSearchRequest {
            query: "MORNING".to_string(),
            ..Default::default()
        };
        let result = search_inspiration_cases(bundled_catalog(), &request);
        assert_eq!(result.total, 1);
        assert_eq!(result.hits[0].id, "gpt-placeholder-morning-cafe");
        // 命中带来源标签，模型才知道这条是哪个库的
        assert_eq!(result.hits[0].source_label, INSPIRATION_SOURCE_LABEL);

        for query in ["晨光", "绘画感", "清晨"] {
            let request = InspirationSearchRequest {
                query: query.to_string(),
                ..Default::default()
            };
            assert!(
                search_inspiration_cases(bundled_catalog(), &request).total >= 1,
                "搜不到：{query}"
            );
        }
    }

    #[test]
    fn search_clamps_the_limit_and_still_reports_the_true_total() {
        let catalog = bundled_catalog();
        let every = InspirationSearchRequest::default();
        let all = search_inspiration_cases(catalog, &every);
        assert_eq!(all.total, 5);
        assert_eq!(
            all.hits.len(),
            DEFAULT_INSPIRATION_SEARCH_HITS.min(all.total)
        );

        let zero = InspirationSearchRequest {
            limit: Some(0),
            ..Default::default()
        };
        assert_eq!(search_inspiration_cases(catalog, &zero).hits.len(), 1);

        let huge = InspirationSearchRequest {
            limit: Some(999),
            ..Default::default()
        };
        let clamped = search_inspiration_cases(catalog, &huge);
        assert_eq!(clamped.total, 5);
        assert_eq!(clamped.hits.len(), 5);
    }

    #[test]
    fn search_can_be_narrowed_to_one_source_and_one_category() {
        let catalog = bundled_catalog();
        let handdraw_only = InspirationSearchRequest {
            source_id: Some(HANDDRAW_SOURCE_ID.to_string()),
            ..Default::default()
        };
        let result = search_inspiration_cases(catalog, &handdraw_only);
        assert_eq!(result.total, 2);
        assert!(
            result
                .hits
                .iter()
                .all(|hit| hit.source_id == HANDDRAW_SOURCE_ID)
        );

        let info_graphic = InspirationSearchRequest {
            category: Some("信息图".to_string()),
            ..Default::default()
        };
        let result = search_inspiration_cases(catalog, &info_graphic);
        assert_eq!(result.total, 1);
        assert_eq!(result.hits[0].id, "handraw-placeholder-chalk-board");
    }

    #[test]
    fn find_returns_none_for_an_unknown_source_or_case() {
        let catalog = bundled_catalog();
        assert!(
            find_inspiration_case(
                catalog,
                INSPIRATION_SOURCE_ID,
                "gpt-placeholder-product-bottle"
            )
            .is_some()
        );
        assert!(find_inspiration_case(catalog, INSPIRATION_SOURCE_ID, "nope").is_none());
        assert!(find_inspiration_case(catalog, "nope", "gpt-placeholder-product-bottle").is_none());
        // 路径解析出来是站内路径，route 层拼 URL 时才用得上
        let case = find_inspiration_case(
            catalog,
            INSPIRATION_SOURCE_ID,
            "gpt-placeholder-product-bottle",
        )
        .unwrap();
        assert_eq!(
            case.image_path,
            "/images/gpt-placeholder-product-bottle.png"
        );
    }
}
