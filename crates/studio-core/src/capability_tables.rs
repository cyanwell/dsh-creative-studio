//! 各家的比例 / 清晰度选项，以及「比例 + 档位 → 像素」。
//!
//! 移植自 dsh-image-gen 0.8.5（Apache-2.0, Copyright (c) 2026 shanliuling）：
//! src/capabilities.ts（各家选项与 ratio→像素表）、src/openai-output.ts
//! （OpenAI 官方尺寸/质量表、GIF 请求字段与帧尺寸校验）、src/studio.ts
//! （兼容通道表归一化 openAICompatTable 与只降不升的 openAIRequestSize）、
//! src/xai-params.ts（xAI 认哪些比例）。
//!
//! 这一块决定「能不能出图」，所以数据照抄上游而不是照厂商文档重写 ——
//! 文档漏掉的那几档（DashScope 的 512、Seedream 5.0 pro 的 1.5K、
//! OpenAI 只给两条长条开的 4K）恰恰是用户真会选到的。
//!
//! ★ 订阅通道（chatgpt-sub / grok-sub / google-sub）在这一版 Provider 枚举里还不存在，
//!   所以没有它们的行。将来加进来时，与对应云端家的差异只有三处：
//!   比例表多一个 auto、chatgpt-sub 的质量多 xhigh/max、
//!   google-sub 用 standard/hd 两档（hd 即 4K）而 Google 云走 1K/2K/4K。

use std::collections::BTreeMap;

use studio_api::{
    ApiError, ApiErrorCode, GIF_FRAME_COUNT_RANGE, GIF_FRAME_DURATION_RANGE, Provider, tier_rank,
};

use crate::ratio_labels::{LabelLang, ratio_label};

/// 「比例 → 档位 → 尺寸」。与 studio_api::ModelCapability::size_table 同形。
pub type SizeTable = BTreeMap<String, BTreeMap<String, String>>;

/// 常量表的行类型：比例 + 该比例的档位表（档位标签, 像素）。
/// 用常量而不是运行时 BTreeMap，是因为这些表只读、且一次请求只查一两次。
pub type Rows = [(&'static str, &'static [(&'static str, &'static str)])];

/// TS 的 StudioOption：值 + 给人看的标签。
/// 界面要标签（「1:1 方形」「标准（推荐）」），接口要值，两者不能混。
///
/// ★ 复用 studio_api 那一份，不在这里另定义一个同名的。
///   同名不同源最危险的地方在于**能编译**：一处产出、另一处消费时类型不匹配才报错，
///   而在此之前读代码的人会以为是同一个东西。
pub use studio_api::StudioOption;

// ─────────────────────────── 数据表 ───────────────────────────

/// Google 的 10 档比例（capabilities.ts:135-140）。
/// 上游其实给 14 档；宽条 1:4/4:1/1:8/8:1 与 512 档刻意不进：
/// 512 在换成 pro 模型时会直接失败，宽条在本工作台没有使用场景。
pub const GOOGLE_RATIOS: &[&str] = &[
    "1:1", "3:2", "2:3", "4:3", "3:4", "4:5", "5:4", "16:9", "9:16", "21:9",
];

/// xAI 选择器上露出的比例（capabilities.ts:165）。
/// ★ 与线上可用集合（XAI_WIRE_RATIOS）不是一回事：选择器只给常见的 8 档 + auto。
pub const XAI_PICKER_RATIOS: &[&str] = &[
    "auto", "1:1", "3:2", "2:3", "4:3", "3:4", "16:9", "9:16", "21:9",
];

/// xAI 线上真正接受的比例（xai-params.ts:2）。手填 size 还原成比例后按这张表校验。
pub const XAI_WIRE_RATIOS: &[&str] = &[
    "1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "2:1", "1:2", "19.5:9", "9:19.5", "20:9",
    "9:20", "21:9", "5:2",
];

/// OpenAI 形状自由尺寸契约下的一档一个像素（capabilities.ts:37-45）。
/// 这是选择器用的表；openai 真正下发时走官方分档表（见下面两张）。
pub const OPENAI_SIZE_ROWS: &Rows = &[
    ("1:1", &[("", "1024x1024")]),
    ("3:2", &[("", "1536x1024")]),
    ("2:3", &[("", "1024x1536")]),
    ("4:3", &[("", "1152x864")]),
    ("3:4", &[("", "864x1152")]),
    ("16:9", &[("", "1536x864")]),
    ("9:16", &[("", "864x1536")]),
];

/// OpenAI 官方尺寸表（openai-output.ts:9-17），按档位分。
/// ★ 只有 16:9 / 9:16 有 4K：方图与 4:3 到 2K 就封顶，这是官方契约，不是我们省事。
pub const OPENAI_OFFICIAL_ROWS: &Rows = &[
    // ★ 使用真实兼容上游实测过一批尺寸，结果如下：
    //
    //   请求            实际返回        结论
    //   1024x1024   -> 1254x1254     改写了
    //   1536x1024   -> 1536x1024     原样
    //   1024x1536   -> 1024x1536     原样
    //   2048x2048   -> 2048x2048     原样
    //   2048x1152   -> 2048x1153     差 1 像素
    //   1152x2048   -> 1153x2048     差 1 像素
    //   512x512     -> 1254x1254     **完全无视**
    //   auto        -> 1278x1231     自动挑
    //
    //   所以：512 那档**不能给**——用户选了 512，拿回来 1254，会以为程序坏了。
    //   2048 那几档是真的能出，加进来。
    //   1 像素的偏差无害（是它内部的取整），但界面要能如实显示"实际尺寸"。
    // ★ 档位名必须保持 1K/2K/4K 这种**语义名**，不能换成一串像素。
    //
    //   我试过一次把 key 换成 "1024"/"2048"：测试立刻红了，因为
    //   「请求的档位名在表里找不到」这条回落逻辑是按名字判的 ——
    //   换成像素之后，`4:3` 请求 "4K" 找不到，直接掉到**最低档** 1152x864，
    //   而不是原本期望的「回落到表里最高档」。
    //
    //   界面上要显示像素，那是 value -> 显示文案 的映射，不该塞进 key。
    ("1:1", &[("1K", "1024x1024"), ("2K", "2048x2048")]),
    ("3:2", &[("1K", "1536x1024"), ("2K", "2304x1536")]),
    ("2:3", &[("1K", "1024x1536"), ("2K", "1536x2304")]),
    ("4:3", &[("1K", "1152x864"), ("2K", "2048x1536")]),
    ("3:4", &[("1K", "864x1152"), ("2K", "1536x2048")]),
    ("16:9", &[("1K", "1536x864"), ("2K", "2048x1152"), ("4K", "3840x2160")]),
    ("9:16", &[("1K", "864x1536"), ("2K", "1152x2048"), ("4K", "2160x3840")]),
];

/// 老模型（非 gpt-image-2.x）只有这三档（openai-output.ts:26-27）。
/// 照抄的意义：给老模型发 4:3，上游不是「就近处理」，是整条请求失败。
pub const LEGACY_OPENAI_ROWS: &Rows = &[
    ("1:1", &[("1K", "1024x1024")]),
    ("3:2", &[("1K", "1536x1024")]),
    ("2:3", &[("1K", "1024x1536")]),
];

/// Seedream 5.0（老型号）的官方表（capabilities.ts:48-57），2K/3K/4K。
pub const SEEDREAM_ROWS: &Rows = &[
    ("1:1", &[("2K", "2048x2048"), ("3K", "3072x3072"), ("4K", "4096x4096")]),
    ("4:3", &[("2K", "2304x1728"), ("3K", "3456x2592"), ("4K", "4704x3520")]),
    ("3:4", &[("2K", "1728x2304"), ("3K", "2592x3456"), ("4K", "3520x4704")]),
    ("16:9", &[("2K", "2848x1600"), ("3K", "4096x2304"), ("4K", "5504x3040")]),
    ("9:16", &[("2K", "1600x2848"), ("3K", "2304x4096"), ("4K", "3040x5504")]),
    ("3:2", &[("2K", "2496x1664"), ("3K", "3744x2496"), ("4K", "4992x3328")]),
    ("2:3", &[("2K", "1664x2496"), ("3K", "2496x3744"), ("4K", "3328x4992")]),
    ("21:9", &[("2K", "3136x1344"), ("3K", "4704x2016"), ("4K", "6240x2656")]),
];

/// Seedream 5.0 pro / flash 与 5.5 的表（capabilities.ts:63-72）：只有 1K/1.5K/2K。
///
/// ★ 为什么必须按模型分两张表：这两代档位集合互不相交的那部分就是坑 ——
///   给 pro 发 4K 是整条请求失败，给老型号发 1.5K 也是。用一张表糊过去必然错一半。
pub const SEEDREAM_PRO_ROWS: &Rows = &[
    ("1:1", &[("1K", "1024x1024"), ("1.5K", "1536x1536"), ("2K", "2048x2048")]),
    ("4:3", &[("1K", "1152x864"), ("1.5K", "1792x1344"), ("2K", "2368x1776")]),
    ("3:4", &[("1K", "864x1152"), ("1.5K", "1344x1792"), ("2K", "1776x2368")]),
    ("16:9", &[("1K", "1424x800"), ("1.5K", "2048x1152"), ("2K", "2816x1584")]),
    ("9:16", &[("1K", "800x1424"), ("1.5K", "1152x2048"), ("2K", "1584x2816")]),
    ("3:2", &[("1K", "1248x832"), ("1.5K", "1872x1248"), ("2K", "2496x1664")]),
    ("2:3", &[("1K", "832x1248"), ("1.5K", "1248x1872"), ("2K", "1664x2496")]),
    ("21:9", &[("1K", "1568x672"), ("1.5K", "2352x1008"), ("2K", "3136x1344")]),
];

/// qwen-image-3.0 的 512 / 1K / 2K（capabilities.ts:80-88），边长上限 2048。
/// ★ 表里不写 standard：它不是档位，是历史遗留的「中间尺寸」别名，
///   由 normalize_tier 折成 1K。把别名当档位塞进表里，它就会出现在清晰度下拉框里。
pub const DASHSCOPE_ROWS: &Rows = &[
    ("1:1", &[("512", "512x512"), ("1K", "1024x1024"), ("2K", "2048x2048")]),
    ("3:2", &[("512", "768x512"), ("1K", "1536x1024"), ("2K", "2046x1364")]),
    ("2:3", &[("512", "512x768"), ("1K", "1024x1536"), ("2K", "1364x2046")]),
    ("4:3", &[("512", "640x480"), ("1K", "1152x864"), ("2K", "2048x1536")]),
    ("3:4", &[("512", "480x640"), ("1K", "864x1152"), ("2K", "1536x2048")]),
    ("16:9", &[("512", "720x405"), ("1K", "1664x928"), ("2K", "2048x1152")]),
    ("9:16", &[("512", "405x720"), ("1K", "928x1664"), ("2K", "1152x2048")]),
];

/// 智谱 glm-image 的 7 个推荐尺寸（capabilities.ts:98-106），32 整除、≤2^22 像素。
/// 只有 hd 一档（cogview-4 才有 standard，而 hd 两个模型都认）。
pub const ZHIPU_ROWS: &Rows = &[
    ("1:1", &[("hd", "1280x1280")]),
    ("3:2", &[("hd", "1568x1056")]),
    ("2:3", &[("hd", "1056x1568")]),
    ("4:3", &[("hd", "1472x1088")]),
    ("3:4", &[("hd", "1088x1472")]),
    ("16:9", &[("hd", "1728x960")]),
    ("9:16", &[("hd", "960x1728")]),
];

/// 兼容通道没配 openaiCompatSizes 时的内置表（studio.ts:52-56）。
pub const LEGACY_COMPAT_ROWS: &Rows = &[
    ("1:1", &[("1K", "1024x1024")]),
    ("3:2", &[("1K", "1536x1024")]),
    ("2:3", &[("1K", "1024x1536")]),
];

/// 选择器的偏好顺序（studio.ts:59）。表里没有的比例排在最后、保持原顺序。
pub const RATIO_ORDER: &[&str] = &[
    "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "9:21", "21:9", "1:3", "3:1",
];

/// GIF 拼图 sheet 的最长边（shared.ts:370）。所有帧拼成一张图，单帧越大能放的帧越少。
pub const GIF_SHEET_MAX_EDGE: u32 = 3840;

// ─────────────────────── 表的查/转工具 ───────────────────────

/// 按比例找行。比例大小写无所谓（手填配置里 1:1 与 1:1 带空白都可能出现）。
fn find_row(rows: &Rows, ratio: &str) -> Option<&'static [(&'static str, &'static str)]> {
    let wanted = ratio.trim();
    rows.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
        .map(|(_, tiers)| *tiers)
}

fn rows_to_table(rows: &Rows) -> SizeTable {
    rows.iter()
        .map(|(ratio, tiers)| {
            (
                (*ratio).to_owned(),
                tiers
                    .iter()
                    .map(|(tier, size)| ((*tier).to_owned(), (*size).to_owned()))
                    .collect::<BTreeMap<_, _>>(),
            )
        })
        .collect()
}

fn ratio_names(rows: &Rows) -> Vec<&'static str> {
    rows.iter().map(|(ratio, _)| *ratio).collect()
}

/// 该表全部档位去重后按小到大排（给「可选档位」报错文案、以及 auto 时的夹取用）。
fn union_tiers(rows: &Rows) -> Vec<(&'static str, f64)> {
    let mut tiers: Vec<(&'static str, f64)> = Vec::new();
    for (_, row) in rows.iter() {
        for (tier, _) in row.iter() {
            if let Some(rank) = tier_rank(tier) {
                if !tiers.iter().any(|(known, _)| known == tier) {
                    tiers.push((*tier, rank));
                }
            }
        }
    }
    tiers.sort_by(|left, right| left.1.total_cmp(&right.1));
    tiers
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ApiErrorCode::InvalidRequest,
        message: message.into(),
        retryable: false,
    }
}

fn unsupported(message: impl Into<String>) -> ApiError {
    ApiError {
        code: ApiErrorCode::UnsupportedCapability,
        message: message.into(),
        retryable: false,
    }
}

// ───────────────────── 按模型选表（两家会变） ─────────────────────

/// gpt-image-2 系列收任意 16 整除尺寸（openai-output.ts:19-21）：
/// 前缀 gpt-image-2 之后要么结束、要么接 - 或 . 。老模型只认三档。
pub fn flexible_openai_size_model(model: &str) -> bool {
    match model.trim().strip_prefix("gpt-image-2") {
        Some(rest) => rest.is_empty() || rest.starts_with('-') || rest.starts_with('.'),
        None => false,
    }
}

/// 官方尺寸表按模型选：gpt-image-2.x 用分档表，其余三档。
///
/// ★ 上游还有一层「配置里配了 openaiSizes 就整表用它」（openai-output.ts:24）。
///   那层属于配置，不属于这张常量表 —— 由调用方决定，本函数只给官方默认。
pub fn official_size_rows(model: &str) -> &'static Rows {
    if flexible_openai_size_model(model) {
        OPENAI_OFFICIAL_ROWS
    } else {
        LEGACY_OPENAI_ROWS
    }
}

pub fn official_size_table(model: &str) -> SizeTable {
    rows_to_table(official_size_rows(model))
}

/// 官方质量选项（openai-output.ts:141-144）。
/// - 2.6 代 sunburst / flare 支持 ultra 档位（auto / low / medium / high / ultra）；
/// - 2.5 代 sunburst / flare 同时放行 ultra 及 xhigh / max 档位；
/// - 其余模型保持四档基础值，避免向不支持的模型发送非法质量枚举。
pub fn official_quality_values(model: &str) -> Vec<String> {
    let mut values = vec!["auto".to_owned(), "low".into(), "medium".into(), "high".into()];
    if openai_2_6_extra_effort(model) {
        values.push("ultra".into());
    } else if openai_2_5_extra_effort(model) {
        values.push("ultra".into());
        values.push("xhigh".into());
        values.push("max".into());
    }
    values
}

/// 识别支持扩展质量档位的 gpt-image-2.5 / 2.6 sunburst / flare 模型族（大小写不敏感）。
pub fn is_openai_sunburst_or_flare(model: &str) -> bool {
    openai_2_6_extra_effort(model) || openai_2_5_extra_effort(model)
}

/// 前缀 gpt-image-2.6-sunburst 或 gpt-image-2.6-flare，之后为空或以 - 开头。
fn openai_2_6_extra_effort(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("gpt-image-2.6-") else {
        return false;
    };
    ["sunburst", "flare"].iter().any(|name| match rest.strip_prefix(name) {
        Some(tail) => tail.is_empty() || tail.starts_with('-'),
        None => false,
    })
}

/// 前缀 gpt-image-2.5-sunburst 或 gpt-image-2.5-flare，之后为空或以 - 开头。
fn openai_2_5_extra_effort(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("gpt-image-2.5-") else {
        return false;
    };
    ["sunburst", "flare"].iter().any(|name| match rest.strip_prefix(name) {
        Some(tail) => tail.is_empty() || tail.starts_with('-'),
        None => false,
    })
}

/// Seedream 按模型分两代（capabilities.ts:190）：
/// seedream-5-0-pro / -0-flash（可带日期后缀）与 seedream-5-5 / 5-5-N 走 pro 表。
///
/// ★ 未确认：上游是正则，未来若出现 seedream-5-5-pro 这种名字，按现在的写法会被判成
///   老表（5 后面不是 -数字 结尾）。届时要回头核对上游正则。
pub fn seedream_is_pro(model: &str) -> bool {
    // ★ 真实模型名带厂商前缀：`doubao-seedream-5-0-260128`、`doubao-seedream-5-0-pro-260128`。
    //   直接 strip_prefix("seedream-5-") 会全部落空 —— 而落空意味着**静默用老表**，
    //   于是 pro 模型选 1.5K 会失败，看起来像「这家不支持这个档」。
    //   （这是交付后测试当场抓到的，不是我预想到的。）
    let trimmed = model.trim();
    let trimmed = trimmed.strip_prefix("doubao-").unwrap_or(trimmed);
    let Some(rest) = trimmed.strip_prefix("seedream-5-") else {
        return false;
    };
    for name in ["0-pro", "0-flash"] {
        if let Some(tail) = rest.strip_prefix(name) {
            if tail.is_empty() || tail.starts_with('-') {
                return true;
            }
        }
    }
    match rest.strip_prefix('5') {
        Some("") => true,
        Some(tail) => match tail.strip_prefix('-') {
            Some(digits) => !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()),
            None => false,
        },
        None => false,
    }
}

pub fn seedream_rows(model: &str) -> &'static Rows {
    if seedream_is_pro(model) {
        SEEDREAM_PRO_ROWS
    } else {
        SEEDREAM_ROWS
    }
}

// ──────────────────────── 选项（选择器用） ────────────────────────

/// 该家默认比例。照 TS 的 defaultRatio：只有 seedream / xai 的默认是 auto。
pub fn default_ratio(provider: Provider, _model: &str) -> &'static str {
    match provider {
        Provider::Seedream | Provider::Xai => "auto",
        _ => "1:1",
    }
}

/// 该家默认档位。照 TS 的 defaultQuality。
/// ★ seedream 两代的默认都是 2K（pro 表里 2K 最高，1K/1.5K 是备选）。
pub fn default_quality(provider: Provider, _model: &str) -> &'static str {
    match provider {
        Provider::OpenAi => "auto",
        Provider::OpenAiCompat => "standard",
        Provider::Seedream => "2K",
        Provider::DashScope => "1K",
        Provider::Xai => "1k",
        Provider::Zhipu => "hd",
        Provider::Google => "1K",
    }
}

/// 比例候选值，顺序照 TS。
///
/// ★ OpenAiCompat 给的是「没配表时」的三档内置表；配了表就以
///   compat_groups 的顺序为准（那边会按 RATIO_ORDER 重排）。
pub fn ratio_values(provider: Provider, model: &str) -> Vec<String> {
    let rows: &Rows = match provider {
        Provider::Google => {
            return GOOGLE_RATIOS.iter().map(|value| (*value).to_owned()).collect()
        }
        Provider::Xai => {
            return XAI_PICKER_RATIOS
                .iter()
                .map(|value| (*value).to_owned())
                .collect()
        }
        Provider::OpenAi => OPENAI_SIZE_ROWS,
        Provider::OpenAiCompat => LEGACY_COMPAT_ROWS,
        Provider::Seedream => seedream_rows(model),
        Provider::DashScope => DASHSCOPE_ROWS,
        Provider::Zhipu => ZHIPU_ROWS,
    };
    let mut values: Vec<String> = ratio_names(rows).into_iter().map(str::to_owned).collect();
    if provider == Provider::Seedream {
        // seedream 的 auto 单独排头：它表示「不发像素、让模型按提示词挑比例」。
        values.insert(0, "auto".to_owned());
    }
    values
}

/// 清晰度候选值，顺序照 TS（= 表的档位并集，按小到大）。
pub fn quality_values(provider: Provider, model: &str) -> Vec<String> {
    match provider {
        Provider::Google => vec!["1K".into(), "2K".into(), "4K".into()],
        Provider::OpenAi => official_quality_values(model),
        // 兼容通道的渠道默认值（__default__）不在这里：它不是发给上游的值。
        // 已知的 gpt-image-2.5/2.6 sunburst/flare 走完整官方质量表（放行 ultra）。
        Provider::OpenAiCompat => {
            if is_openai_sunburst_or_flare(model) {
                official_quality_values(model)
            } else {
                ["auto", "low", "medium", "high"]
                    .map(str::to_owned)
                    .to_vec()
            }
        }
        Provider::Seedream => union_tiers(seedream_rows(model))
            .into_iter()
            .map(|(tier, _)| tier.to_owned())
            .collect(),
        Provider::DashScope => union_tiers(DASHSCOPE_ROWS)
            .into_iter()
            .map(|(tier, _)| tier.to_owned())
            .collect(),
        Provider::Xai => vec!["1k".into(), "2k".into()],
        Provider::Zhipu => vec!["hd".into()],
    }
}

/// 档位标签。界面上「标准（推荐）」「高清」这些字是 TS 里写死的，照抄，
/// 不然中英文档位混在一列里认不出哪个是推荐值。
fn quality_label(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => "自动".into(),
        "standard" => "标准（推荐）".into(),
        "hd" => "高清".into(),
        "1k" => "1K".into(),
        "2k" => "2K".into(),
        _ => value.to_owned(),
    }
}

pub fn ratio_options(provider: Provider, model: &str) -> Vec<StudioOption> {
    ratio_values(provider, model)
        .into_iter()
        .map(|value| {
            let label = ratio_label(&value, LabelLang::Zh).to_owned();
            StudioOption { value, label }
        })
        .collect()
}

/// 优先依据模型实际 `capability.size_table` 的有效比例键生成选择器选项（按 `RATIO_ORDER` 排序），
/// 避免 `OpenAiCompat` 等渠道被 `LEGACY_COMPAT_ROWS` 硬编码截断为仅 3 档比例；
/// 若 `size_table` 为空或无有效条目，则回退到 `ratio_options(provider, model)`。
pub fn ratio_options_for_capability(
    provider: Provider,
    model: &str,
    capability: &studio_api::ModelCapability,
) -> Vec<StudioOption> {
    if !capability.size_table.is_empty() {
        let mut ratios: Vec<String> = Vec::new();
        for (raw_ratio, tiers) in &capability.size_table {
            let ratio = raw_ratio.trim();
            if ratio.is_empty()
                || !tiers.values().any(|size| !size.trim().is_empty())
                || ratios.iter().any(|existing| existing.eq_ignore_ascii_case(ratio))
            {
                continue;
            }
            ratios.push(ratio.to_owned());
        }
        if !ratios.is_empty() {
            ratios.sort_by_key(|ratio| ratio_position(ratio));
            if matches!(provider, Provider::Seedream | Provider::Xai)
                && !ratios.iter().any(|ratio| ratio.eq_ignore_ascii_case("auto"))
            {
                ratios.insert(0, "auto".to_owned());
            }
            return ratios
                .into_iter()
                .map(|value| {
                    let label = ratio_label(&value, LabelLang::Zh).to_owned();
                    StudioOption { value, label }
                })
                .collect();
        }
    }
    ratio_options(provider, model)
}

pub fn quality_options(provider: Provider, model: &str) -> Vec<StudioOption> {
    quality_values(provider, model)
        .into_iter()
        .map(|value| {
            let label = quality_label(&value);
            StudioOption { value, label }
        })
        .collect()
}

/// 优先依据模型实际 `capability.qualities` 生成清晰度/质量选项；留空时回退到通道推荐表。
pub fn quality_options_for_capability(
    provider: Provider,
    model: &str,
    capability: &studio_api::ModelCapability,
) -> Vec<StudioOption> {
    let explicit: Vec<String> = capability
        .qualities
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    if !explicit.is_empty() {
        return explicit
            .into_iter()
            .map(|value| {
                let label = quality_label(&value);
                StudioOption { value, label }
            })
            .collect();
    }
    quality_options(provider, model)
}

// ───────────────────── 档位归一化（别名 / 大小写） ─────────────────────

/// 把用户选的档位折成表里的写法。
///
/// ★ 必做的两件：
/// - DashScope 的 standard 就是 1K（capabilities.ts:93 的 dashscopeTier）。
///   不折的话它会顺着「档位名解析不出数值 → 取最低档」的规则落到 512，
///   用户的「标准」悄悄变成一半大小的图。
/// - Google 要大写 1K/2K/4K，xAI 要小写 1k/2k：大小写错了上游直接拒。
pub fn normalize_tier(provider: Provider, model: &str, tier: &str) -> String {
    let trimmed = tier.trim();
    if trimmed.is_empty() {
        return default_quality(provider, model).to_owned();
    }
    match provider {
        Provider::Google => trimmed.to_ascii_uppercase(),
        Provider::Xai => trimmed.to_ascii_lowercase(),
        Provider::DashScope => {
            if trimmed.eq_ignore_ascii_case("standard") {
                "1K".to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        _ => trimmed.to_owned(),
    }
}

// ───────────────────── 核心：比例 + 档位 → 像素 ─────────────────────

/// 求一次请求真正该发的像素尺寸。
///
/// 返回 Ok(None) = 这家不发像素：Google 只认 aspect_ratio + image_size，
/// xAI 只认 aspect_ratio + resolution。别为了让签名统一就替它们编一个像素值。
///
/// 语义（照 studio.ts:97-128 的 openAIRequestSize，一个字都没松）：
/// - 只降不升：取「不超过请求档位的最大档」。猜高一档就是悄悄多花用户的钱；
/// - 档位名解析不出数值 → 落到该比例最低档（由 studio_api::size_for_in 负责）；
/// - 该比例存在但所有档位都高于请求 → 返回错误，绝不静默抬高。
///
/// compat_table 只对 Provider::OpenAiCompat 有意义（那家的表在渠道配置里）；
/// 其余六家传 None。不想多传一个参数就用 size_for。
pub fn size_for_with_compat(
    compat_table: Option<&SizeTable>,
    provider: Provider,
    model: &str,
    ratio: &str,
    tier: &str,
) -> Result<Option<String>, ApiError> {
    let ratio = ratio.trim();
    let ratio = if ratio.is_empty() {
        default_ratio(provider, model).to_owned()
    } else {
        ratio.to_owned()
    };
    let tier = normalize_tier(provider, model, tier);

    match provider {
        // 这两家没有像素概念（见函数文档）。
        Provider::Google | Provider::Xai => Ok(None),
        Provider::OpenAi => {
            let rows = official_size_rows(model);
            // 未知比例走「朝向兜底」而不是报错：官方表只有 7 个比例，
            // 而工具 schema 允许手填任意 W:H，报错会把以前能出去的请求打死。
            if find_row(rows, &ratio).is_none() {
                return Ok(Some(orientation_size(&ratio)));
            }
            resolve_down(rows, &ratio, &tier)
                .map(Some)
                .ok_or_else(|| tier_too_high(rows, &ratio, &tier, provider))
        }
        Provider::OpenAiCompat => {
            let fallback = rows_to_table(LEGACY_COMPAT_ROWS);
            let table = compat_table.unwrap_or(&fallback);
            compat_request_size(table, &ratio, &tier).map(Some)
        }
        Provider::Seedream => {
            let rows = seedream_rows(model);
            if ratio.eq_ignore_ascii_case("auto") {
                // auto 时上游认档位标签本身（2K），由模型按提示词挑比例。
                // 这里唯一要防的是「标签高于这张表能给的最大档」—— 那就夹到最大档，
                // 因为再往上必然失败，而失败比降一档更糟。
                return clamp_to_table(rows, &tier, provider).map(Some);
            }
            if find_row(rows, &ratio).is_none() {
                return Err(unknown_ratio(rows, &ratio, provider));
            }
            resolve_down(rows, &ratio, &tier)
                .map(Some)
                .ok_or_else(|| tier_too_high(rows, &ratio, &tier, provider))
        }
        Provider::DashScope | Provider::Zhipu => {
            let rows: &Rows = if provider == Provider::DashScope {
                DASHSCOPE_ROWS
            } else {
                ZHIPU_ROWS
            };
            if find_row(rows, &ratio).is_none() {
                return Err(unknown_ratio(rows, &ratio, provider));
            }
            resolve_down(rows, &ratio, &tier)
                .map(Some)
                .ok_or_else(|| tier_too_high(rows, &ratio, &tier, provider))
        }
    }
}

/// 不带渠道配置表的入口（六家用它；兼容通道退回内置三档表）。
pub fn size_for(
    provider: Provider,
    model: &str,
    ratio: &str,
    tier: &str,
) -> Result<Option<String>, ApiError> {
    size_for_with_compat(None, provider, model, ratio, tier)
}

/// 只降不升的求解本体。
///
/// ★ 为什么不在这里重写一遍排序：语义只该有一份 —— studio_api::size_for_in
///   是全仓共用的那条（含「档位名全是文字就按字面命中」的特例）。
///   这里只负责把常量行喂给它，避免两处实现慢慢长歪。
fn resolve_down(rows: &Rows, ratio: &str, tier: &str) -> Option<String> {
    let row = find_row(rows, ratio)?;
    let mut table = SizeTable::new();
    table.insert(
        ratio.to_owned(),
        row.iter().map(|(t, s)| ((*t).to_owned(), (*s).to_owned())).collect(),
    );
    studio_api::size_for_in(&table, ratio, tier)
}

/// seedream auto 用：把档位夹进这张表能给的范围。
/// 解析不出数值的文字档位原样放行（上游认它，拦下来反而多一个失败点）。
fn clamp_to_table(rows: &Rows, tier: &str, provider: Provider) -> Result<String, ApiError> {
    let Some(wanted) = tier_rank(tier) else {
        return Ok(tier.to_owned());
    };
    let tiers = union_tiers(rows);
    if let Some((label, rank)) = tiers.iter().rev().find(|(_, rank)| *rank <= wanted) {
        // 正好等于某档就原样发（保住用户写的写法），否则落到低一档。
        return Ok(if rank.total_cmp(&wanted).is_eq() {
            tier.to_owned()
        } else {
            (*label).to_owned()
        });
    }
    let lowest = tiers.first().map(|(label, _)| *label).unwrap_or("1K");
    Err(unsupported(format!(
        "{} 的最低清晰度是 {lowest}，无法用 {tier} 出图，请选 {lowest} 或更高",
        provider.display_name()
    )))
}

fn unknown_ratio(rows: &Rows, ratio: &str, provider: Provider) -> ApiError {
    unsupported(format!(
        "{} 不支持 {ratio} 比例（可选：{}）",
        provider.display_name(),
        ratio_names(rows).join(", ")
    ))
}

fn tier_too_high(rows: &Rows, ratio: &str, tier: &str, provider: Provider) -> ApiError {
    let available = find_row(rows, ratio)
        .map(|row| row.iter().map(|(t, _)| *t).collect::<Vec<_>>())
        .unwrap_or_default();
    unsupported(format!(
        "{} 的 {ratio} 比例不支持 {tier} 清晰度（可用档位：{}），请降低清晰度或更换比例",
        provider.display_name(),
        available.join(" / ")
    ))
}

/// 表里没有这个比例时给的「朝向兜底」（studio.ts:111-119）。
///
/// 为什么不直接给 1024x1024：竖构图请求被改成方图，用户会以为是提示词没生效。
/// 生成器每个轴只认一个边长，所以竖的给高的、横的给宽的。
fn orientation_size(ratio: &str) -> String {
    let Some((width, height)) = ratio.split_once(':') else {
        return "1024x1024".to_owned();
    };
    let (Ok(width), Ok(height)) = (width.trim().parse::<f64>(), height.trim().parse::<f64>()) else {
        return "1024x1024".to_owned();
    };
    if !(width.is_finite() && height.is_finite()) || width <= 0.0 || height <= 0.0 {
        return "1024x1024".to_owned();
    }
    if height > width {
        "1024x1536".to_owned()
    } else if width > height {
        "1536x1024".to_owned()
    } else {
        "1024x1024".to_owned()
    }
}

// ───────────────────── 兼容通道：表归一化 + 求尺寸 ─────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct CompatTier {
    pub tier: String,
    pub size: String,
    /// 档位排序权重（studio_api::tier_rank）。选择器按它排，不按字符串。
    pub rank: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompatGroup {
    pub ratio: String,
    pub tiers: Vec<CompatTier>,
}

/// 归一化渠道配置里的尺寸表（studio.ts:73-90）。
///
/// 三条都要做，少一条就会被一个手误拖垮整个工作台：
/// - 空尺寸串丢掉（配了键没填值）；
/// - 档位名解析不出数值的丢掉（1k 拼成 1Kk）；
/// - 比例里一个可用档位都不剩就整条丢掉（否则选择器会出现一个选了必失败的比例）。
///
/// ★ 空表退回内置三档表（LEGACY_COMPAT_ROWS）—— 兼容通道没配表也能出图。
pub fn compat_groups(table: &SizeTable) -> Vec<CompatGroup> {
    let source: Vec<(String, Vec<(String, String)>)> = if table.is_empty() {
        LEGACY_COMPAT_ROWS
            .iter()
            .map(|(ratio, tiers)| {
                (
                    (*ratio).to_owned(),
                    tiers
                        .iter()
                        .map(|(tier, size)| ((*tier).to_owned(), (*size).to_owned()))
                        .collect(),
                )
            })
            .collect()
    } else {
        table
            .iter()
            .map(|(ratio, tiers)| {
                (
                    ratio.clone(),
                    tiers.iter().map(|(t, s)| (t.clone(), s.clone())).collect(),
                )
            })
            .collect()
    };

    let mut groups: Vec<CompatGroup> = Vec::new();
    for (ratio, tiers) in source {
        let mut ranked: Vec<CompatTier> = tiers
            .iter()
            .filter(|(_, size)| !size.trim().is_empty())
            .filter_map(|(tier, size)| {
                tier_rank(tier).map(|rank| CompatTier {
                    tier: tier.trim().to_owned(),
                    size: size.trim().to_owned(),
                    rank,
                })
            })
            .collect();
        if ranked.is_empty() {
            continue;
        }
        ranked.sort_by(|left, right| left.rank.total_cmp(&right.rank));
        groups.push(CompatGroup {
            ratio: ratio.trim().to_owned(),
            tiers: ranked,
        });
    }
    groups.sort_by_key(|group| ratio_position(&group.ratio));
    groups
}

fn ratio_position(ratio: &str) -> usize {
    RATIO_ORDER
        .iter()
        .position(|known| known.eq_ignore_ascii_case(ratio))
        .unwrap_or(RATIO_ORDER.len())
}

/// 归一化后的表（丢掉坏档位、档位按序），供按比例查尺寸。
fn normalized_table(table: &SizeTable) -> SizeTable {
    compat_groups(table)
        .into_iter()
        .map(|group| {
            (
                group.ratio,
                group
                    .tiers
                    .into_iter()
                    .map(|tier| (tier.tier, tier.size))
                    .collect::<BTreeMap<_, _>>(),
            )
        })
        .collect()
}

/// 兼容通道的一次请求该发什么尺寸（studio.ts:107-128）。
///
/// 与其它家的两点不同：
/// - 比例不在表里不报错，走朝向兜底（表是用户配的，配漏一个比例不该锁死整家）；
/// - 比例在表里但所有档位都高于请求 → 报错（这条与别家一致，绝不偷偷加钱）。
pub fn compat_request_size(table: &SizeTable, ratio: &str, tier: &str) -> Result<String, ApiError> {
    let ratio = ratio.trim();
    let table = normalized_table(table);
    let tier = tier.trim();
    let Some(row) = table.get(ratio) else {
        return Ok(orientation_size(ratio));
    };
    let resolved = studio_api::size_for_in(&table, ratio, tier).or_else(|| {
        // 空档位是「没选」而不是「选了最低档」：取该比例最低档，不报错。
        if tier.is_empty() {
            row.values().next().cloned()
        } else {
            None
        }
    });
    resolved.ok_or_else(|| {
        let available = row.keys().cloned().collect::<Vec<_>>().join(" / ");
        unsupported(format!(
            "该比例不支持 {tier} 清晰度（可用档位：{available}），请降低清晰度或更换比例"
        ))
    })
}

/// 兼容通道的默认比例 = 归一化后的第一条。表全坏时退回 1:1。
pub fn compat_default_ratio(table: &SizeTable) -> String {
    compat_groups(table)
        .first()
        .map(|group| group.ratio.clone())
        .unwrap_or_else(|| "1:1".to_owned())
}

/// 兼容通道的档位候选 = 各比例档位的并集（studio.ts:187-189）。
pub fn compat_quality_values(table: &SizeTable) -> Vec<String> {
    let mut merged: Vec<CompatTier> = Vec::new();
    for group in compat_groups(table) {
        for tier in group.tiers {
            if !merged.iter().any(|known| known.tier == tier.tier) {
                merged.push(tier);
            }
        }
    }
    merged.sort_by(|left, right| left.rank.total_cmp(&right.rank));
    merged.into_iter().map(|tier| tier.tier).collect()
}

// ───────────────────── GIF：请求字段与帧尺寸 ─────────────────────

/// OpenAI images 请求里的输出格式字段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputRequestFields {
    /// gif / svg / None（普通静态图，不发这个字段）。
    pub output_format: Option<String>,
    pub frame_count: Option<u8>,
    pub frame_duration_ms: Option<u16>,
}

impl OutputRequestFields {
    pub fn is_gif(&self) -> bool {
        self.output_format.as_deref() == Some("gif")
    }
}

/// 把一次调用的输出格式参数摊成请求字段（openai-output.ts:75-96）。
///
/// 三种「不给」是三种不同的东西，不能合并：
/// - 什么都不给 → 静态图，三个字段都不发；
/// - 只给帧参数 → 报错（默默丢掉等于让用户以为动图生效了）；
/// - svg + 帧参数 → 报错（SVG 是单张矢量图，帧无处可放）。
pub fn output_request_fields(
    output_format: Option<&str>,
    frame_count: Option<u8>,
    frame_duration_ms: Option<u16>,
) -> Result<OutputRequestFields, ApiError> {
    let format = output_format.map(|value| value.trim().to_ascii_lowercase());
    match format.as_deref() {
        None => {
            if frame_count.is_some() || frame_duration_ms.is_some() {
                return Err(invalid(
                    "frame_count / frame_duration_ms 仅在 output_format=gif 时有效；静态图请去掉这两个参数",
                ));
            }
            Ok(OutputRequestFields::default())
        }
        Some("svg") => {
            if frame_count.is_some() || frame_duration_ms.is_some() {
                return Err(invalid(
                    "frame_count / frame_duration_ms 仅用于 GIF；SVG 是单张矢量图",
                ));
            }
            Ok(OutputRequestFields {
                output_format: Some("svg".to_owned()),
                ..Default::default()
            })
        }
        Some("gif") => {
            if let Some(count) = frame_count {
                if !GIF_FRAME_COUNT_RANGE.contains(&count) {
                    return Err(invalid(format!(
                        "GIF frame_count 须为 {} 到 {} 的整数",
                        GIF_FRAME_COUNT_RANGE.start(),
                        GIF_FRAME_COUNT_RANGE.end()
                    )));
                }
            }
            if let Some(duration) = frame_duration_ms {
                if !GIF_FRAME_DURATION_RANGE.contains(&duration) {
                    return Err(invalid(format!(
                        "GIF frame_duration_ms 须为 {} 到 {} 的整数",
                        GIF_FRAME_DURATION_RANGE.start(),
                        GIF_FRAME_DURATION_RANGE.end()
                    )));
                }
            }
            Ok(OutputRequestFields {
                output_format: Some("gif".to_owned()),
                frame_count,
                frame_duration_ms,
            })
        }
        Some(other) => Err(invalid(format!(
            "不支持的 output_format: {other}；仅支持 gif 与 svg"
        ))),
    }
}

/// 只要 GIF 字段：不是 GIF 就给空（openai-output.ts:99-107）。
pub fn gif_request_fields(
    output_format: Option<&str>,
    frame_count: Option<u8>,
    frame_duration_ms: Option<u16>,
) -> Result<OutputRequestFields, ApiError> {
    let fields = output_request_fields(output_format, frame_count, frame_duration_ms)?;
    if fields.is_gif() {
        Ok(fields)
    } else {
        Ok(OutputRequestFields::default())
    }
}

/// GIF 的 size 是单帧尺寸（openai-output.ts:126-139）。
///
/// 两条约束与静态图不同，别照搬静态图那套：
/// - 静态图的像素下限（655360）不适用 —— 单帧小是对的，帧越多单帧该越小；
/// - 但最长边仍受 sheet 上限约束（GIF_SHEET_MAX_EDGE）：所有帧会拼成一张图。
/// 边长必须是 16 的倍数（上游按像素块切图，非 16 会留一条窄边）。
pub fn validate_gif_frame_size(size: &str) -> Result<(), ApiError> {
    let Some((width, height)) = studio_api::parse_dimensions(size.trim())? else {
        return Ok(());
    };
    if width % 16 != 0 || height % 16 != 0 {
        return Err(invalid(format!(
            "GIF 单帧尺寸 {size} 无效：边长须为 16 的倍数"
        )));
    }
    if width.max(height) > GIF_SHEET_MAX_EDGE {
        return Err(invalid(format!(
            "GIF 单帧尺寸 {size} 无效：最长边须不超过 {GIF_SHEET_MAX_EDGE}，帧越多单帧应越小"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_list(options: Vec<StudioOption>) -> Vec<String> {
        options.into_iter().map(|option| option.value).collect()
    }

    #[test]
    fn ratio_lists_follow_the_ts_order() {
        assert_eq!(
            ratio_values(Provider::Google, ""),
            ["1:1", "3:2", "2:3", "4:3", "3:4", "4:5", "5:4", "16:9", "9:16", "21:9"]
        );
        // seedream 的 auto 排头，其余按表的顺序
        let seedream = ratio_values(Provider::Seedream, "doubao-seedream-5-0-260128");
        assert_eq!(seedream[0], "auto");
        assert_eq!(seedream.len(), 9);
        // xai 的选择器顺序与 studio.ts 一致（不是线上 wire 集合的顺序）
        assert_eq!(
            ratio_values(Provider::Xai, ""),
            ["auto", "1:1", "3:2", "2:3", "4:3", "3:4", "16:9", "9:16", "21:9"]
        );
        assert_eq!(ratio_values(Provider::Zhipu, "").len(), 7);
        assert_eq!(ratio_values(Provider::OpenAi, "").len(), 7);
    }

    #[test]
    fn option_labels_are_the_chinese_ones() {
        assert_eq!(
            quality_options(Provider::Zhipu, "glm-image"),
            vec![StudioOption {
                value: "hd".into(),
                label: "高清".into()
            }]
        );
        assert_eq!(quality_options(Provider::OpenAiCompat, "")[0].label, "自动");
        assert_eq!(ratio_options(Provider::Google, "")[0].label, "1:1 方形");
        assert_eq!(
            value_list(quality_options(Provider::Seedream, "seedream-5-5")),
            ["1K", "1.5K", "2K"]
        );
    }

    #[test]
    fn google_and_xai_send_no_pixels() {
        // 这两家只有比例 + 清晰度，替它们编一个像素值就是伪造参数
        assert_eq!(size_for(Provider::Google, "", "3:2", "2k").unwrap(), None);
        assert_eq!(size_for(Provider::Xai, "", "3:2", "2K").unwrap(), None);
    }

    #[test]
    fn dashscope_standard_is_the_1k_alias_not_the_lowest_tier() {
        // 不归一化时 standard 解析不出数值，会落到 512 —— 用户的「标准」缩水一半
        assert_eq!(
            size_for(Provider::DashScope, "", "1:1", "standard").unwrap().as_deref(),
            Some("1024x1024")
        );
        assert_eq!(
            size_for(Provider::DashScope, "", "1:1", "512").unwrap().as_deref(),
            Some("512x512")
        );
        // 不填档位 = 该家默认档 1K，不是最低档
        assert_eq!(
            size_for(Provider::DashScope, "", "3:2", "").unwrap().as_deref(),
            Some("1536x1024")
        );
        // 2K 那条是不规则的 2046x1364
        assert_eq!(
            size_for(Provider::DashScope, "", "3:2", "2K").unwrap().as_deref(),
            Some("2046x1364")
        );
    }

    #[test]
    fn a_missing_tier_falls_down_but_never_up() {
        // 4:3 那张 OpenAI 官方表最高到 2048x1536：请求 4K 这个名字表里没有，
        // 要**落到表里最高的那档**，不是报错、也不是编一个 4K 出来。
        // （档位名 2026-12-01 从 1K/2K 改成了字面像素，回落逻辑没变。）
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-flare", "4:3", "4K").unwrap().as_deref(),
            Some("2048x1536")
        );
        // 16:9 才有 4K
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-flare", "16:9", "4K").unwrap().as_deref(),
            Some("3840x2160")
        );
        // 1.5K 在 DashScope 表里没有 → 落到 1K
        assert_eq!(
            size_for(Provider::DashScope, "", "1:1", "1.5K").unwrap().as_deref(),
            Some("1024x1024")
        );
    }

    #[test]
    fn a_tier_below_every_available_tier_is_rejected() {
        // 老 Seedream 最低 2K；给 1K 是「比所有档都低」，该报错而不是把 2048 发出去
        let error =
            size_for(Provider::Seedream, "doubao-seedream-5-0-260128", "1:1", "1K").unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("2K"), "报错要带上可用档位：{}", error.message);
    }

    #[test]
    fn zhipu_has_one_tier_so_the_label_does_not_choose_the_size() {
        // 智谱每个比例只有一个尺寸，任何档位标签都落到那一张（TS 的 sizeFor 同样忽略质量）
        assert_eq!(
            size_for(Provider::Zhipu, "glm-image", "1:1", "hd").unwrap().as_deref(),
            Some("1280x1280")
        );
        assert_eq!(
            size_for(Provider::Zhipu, "glm-image", "16:9", "512").unwrap().as_deref(),
            Some("1728x960")
        );
    }

    #[test]
    fn an_unknown_ratio_is_rejected_with_the_list() {
        let error = size_for(Provider::Zhipu, "glm-image", "21:9", "hd").unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("21:9"));
        assert!(error.message.contains("16:9"));
    }

    #[test]
    fn seedream_picks_a_table_by_model() {
        let classic = "doubao-seedream-5-0-260128";
        let pro = "doubao-seedream-5-0-pro-260128";
        assert!(!seedream_is_pro(classic));
        assert!(seedream_is_pro(pro));
        assert!(seedream_is_pro("seedream-5-5"));
        assert!(seedream_is_pro("seedream-5-5-1"));
        assert!(!seedream_is_pro("seedream-5-5-pro"));

        // 两代的档位集合不同：pro 认 1.5K，老型号不认
        assert_eq!(
            size_for(Provider::Seedream, pro, "1:1", "1.5K").unwrap().as_deref(),
            Some("1536x1536")
        );
        assert_eq!(quality_values(Provider::Seedream, classic), ["2K", "3K", "4K"]);
        assert_eq!(quality_values(Provider::Seedream, pro), ["1K", "1.5K", "2K"]);
    }

    #[test]
    fn seedream_auto_sends_the_tier_label_and_clamps_above_the_table() {
        let classic = "doubao-seedream-5-0-260128";
        assert_eq!(
            size_for(Provider::Seedream, classic, "auto", "2K").unwrap().as_deref(),
            Some("2K")
        );
        // auto 且请求超过表的上限：夹到最大档，因为再往上必然失败
        assert_eq!(
            size_for(Provider::Seedream, classic, "auto", "8K").unwrap().as_deref(),
            Some("4K")
        );
        // 低于最低档仍然报错：不编一个不存在的档
        let error = size_for(Provider::Seedream, classic, "auto", "512").unwrap_err();
        assert!(error.message.contains("2K"), "{}", error.message);
    }

    #[test]
    fn openai_legacy_models_only_know_three_sizes() {
        assert_eq!(ratio_names(official_size_rows("dall-e-like")), ["1:1", "3:2", "2:3"]);
        assert_eq!(
            size_for(Provider::OpenAi, "dall-e-like", "1:1", "4K").unwrap().as_deref(),
            Some("1024x1024")
        );
        // 官方表里有、档位为空的组合：取该家默认档
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-flare", "3:4", "").unwrap().as_deref(),
            Some("864x1152")
        );
        // 未知比例走朝向兜底，而不是报错。
        // 档位传一个**表里不存在**的名字（"zzz"）—— 兜底应当选该比例的最低档，
        // 而不是因为找不到就叫失败。这条同时锁住「档位名不可枚举」这个新契约。
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-flare", "5:7", "1K").unwrap().as_deref(),
            Some("1024x1536")
        );
        assert_eq!(
            size_for(Provider::OpenAi, "gpt-image-2.6-flare", "7:5", "1K").unwrap().as_deref(),
            Some("1536x1024")
        );
    }

    #[test]
    fn official_quality_allows_ultra_for_2_6_and_2_5_sunburst_and_flare() {
        assert_eq!(
            official_quality_values("gpt-image-2.6-sunburst"),
            ["auto", "low", "medium", "high", "ultra"]
        );
        assert_eq!(
            official_quality_values("gpt-image-2.6-flare"),
            ["auto", "low", "medium", "high", "ultra"]
        );
        assert_eq!(
            official_quality_values("gpt-image-2.5-flare"),
            ["auto", "low", "medium", "high", "ultra", "xhigh", "max"]
        );
        assert_eq!(
            official_quality_values("gpt-image-2.5-sunburst-20260101"),
            ["auto", "low", "medium", "high", "ultra", "xhigh", "max"]
        );
        assert_eq!(
            quality_values(Provider::OpenAiCompat, "gpt-image-2.6-sunburst"),
            ["auto", "low", "medium", "high", "ultra"]
        );
        // 2.5 的其它产品线没有扩展档位
        assert_eq!(
            official_quality_values("gpt-image-2.5-flash"),
            ["auto", "low", "medium", "high"]
        );
    }

    fn compat_table() -> SizeTable {
        let mut table = SizeTable::new();
        // bad 不是合法档位名、1.5K 那条尺寸为空 → 两者都该被丢掉
        table.insert(
            "1:1".into(),
            BTreeMap::from([
                ("1K".to_owned(), "1024x1024".to_owned()),
                ("2K".to_owned(), "2048x2048".to_owned()),
                ("bad".to_owned(), "999x999".to_owned()),
                ("1.5K".to_owned(), "   ".to_owned()),
            ]),
        );
        table.insert(
            "16:9".into(),
            BTreeMap::from([("2K".to_owned(), "2048x1152".to_owned())]),
        );
        // 整条都是坏档位 → 整个比例不该出现在选择器里
        table.insert(
            "9:16".into(),
            BTreeMap::from([("nope".to_owned(), "".to_owned())]),
        );
        table
    }

    #[test]
    fn the_compat_table_drops_empty_and_unparseable_tiers() {
        let groups = compat_groups(&compat_table());
        let ratios: Vec<&str> = groups.iter().map(|group| group.ratio.as_str()).collect();
        assert_eq!(ratios, ["1:1", "16:9"], "坏比例与坏档位都该被丢掉");
        assert_eq!(groups[0].tiers.len(), 2);
        assert_eq!(groups[0].tiers[1].tier, "2K", "档位按权重排，不按字符串");
        assert_eq!(compat_quality_values(&compat_table()), ["1K", "2K"]);
        assert_eq!(compat_default_ratio(&compat_table()), "1:1");
        assert_eq!(ratio_position("4:5"), 5);
        assert_eq!(ratio_position("9:21"), 9);
    }

    #[test]
    fn the_compat_request_size_never_raises_the_tier() {
        let table = compat_table();
        assert_eq!(compat_request_size(&table, "1:1", "1K").unwrap(), "1024x1024");
        assert_eq!(compat_request_size(&table, "1:1", "4K").unwrap(), "2048x2048");
        // 比例不在表里 → 朝向兜底，不报错
        assert_eq!(compat_request_size(&table, "3:4", "1K").unwrap(), "1024x1536");
        assert_eq!(compat_request_size(&table, "4:3", "1K").unwrap(), "1536x1024");
        // 档位低于该比例最低档 → 报错，绝不抬高
        let error = compat_request_size(&table, "16:9", "1K").unwrap_err();
        assert_eq!(error.code, ApiErrorCode::UnsupportedCapability);
        assert!(error.message.contains("2K"), "{}", error.message);
    }

    #[test]
    fn an_empty_compat_table_falls_back_to_the_three_builtin_ratios() {
        let table = SizeTable::new();
        assert_eq!(compat_groups(&table).len(), 3);
        assert_eq!(compat_request_size(&table, "2:3", "1K").unwrap(), "1024x1536");
        // 内置表没有 21:9 → 朝向兜底（宽）
        assert_eq!(compat_request_size(&table, "21:9", "1K").unwrap(), "1536x1024");
    }

    #[test]
    fn gif_output_fields_require_the_format_and_reject_svg_frames() {
        assert_eq!(
            output_request_fields(None, None, None).unwrap(),
            OutputRequestFields::default()
        );
        // 只给帧参数：报错，不许静默丢掉
        assert!(output_request_fields(None, Some(9), None).is_err());
        assert!(output_request_fields(Some("svg"), Some(9), None).is_err());
        assert!(output_request_fields(Some("png"), None, None).is_err());
        assert!(output_request_fields(Some("gif"), Some(1), None).is_err());
        assert!(output_request_fields(Some("gif"), None, Some(5)).is_err());
        let gif = output_request_fields(Some("GIF"), Some(12), Some(80)).unwrap();
        assert_eq!(gif.output_format.as_deref(), Some("gif"));
        assert_eq!(gif.frame_count, Some(12));
        assert_eq!(gif.frame_duration_ms, Some(80));
        // 非 GIF 走 gif_request_fields 时给空
        assert_eq!(
            gif_request_fields(Some("svg"), None, None).unwrap(),
            OutputRequestFields::default()
        );
    }

    #[test]
    fn gif_frame_size_must_be_16_divisible_within_the_sheet_edge() {
        assert!(validate_gif_frame_size("auto").is_ok());
        assert!(validate_gif_frame_size("512x512").is_ok());
        assert!(validate_gif_frame_size("3840x2160").is_ok());
        assert!(validate_gif_frame_size("513x512").is_err());
        assert!(validate_gif_frame_size("3860x2160").is_err());
        // 单帧尺寸小是合法的：静态图那套像素下限不适用于 GIF
        assert!(validate_gif_frame_size("64x64").is_ok());
        assert!(validate_gif_frame_size("不是尺寸").is_err());
    }

    #[test]
    fn tier_normalization_matches_each_vendor_wire_format() {
        assert_eq!(normalize_tier(Provider::Google, "", "2k"), "2K");
        assert_eq!(normalize_tier(Provider::Xai, "", "2K"), "2k");
        assert_eq!(normalize_tier(Provider::DashScope, "", " STANDARD "), "1K");
        assert_eq!(normalize_tier(Provider::Zhipu, "", " "), "hd");
        assert_eq!(normalize_tier(Provider::OpenAi, "", ""), "auto");
        assert_eq!(normalize_tier(Provider::Seedream, "", ""), "2K");
    }

    #[test]
    fn the_xai_picker_is_a_subset_of_the_wire_ratios() {
        for ratio in XAI_PICKER_RATIOS.iter().filter(|ratio| **ratio != "auto") {
            assert!(XAI_WIRE_RATIOS.contains(ratio), "{ratio} 不在 wire 集合里");
        }
    }

    #[test]
    fn every_table_row_is_aligned_to_its_vendor_block_size() {
        // 数据表最容易出的错是抄错一位数字：这里兜一层机械校验。
        // OpenAI / Seedream / 智谱的官方表都是块对齐的；DashScope 不是（720x405），故不验。
        for (ratio, tiers) in OPENAI_OFFICIAL_ROWS
            .iter()
            .chain(SEEDREAM_ROWS)
            .chain(SEEDREAM_PRO_ROWS)
        {
            for (tier, size) in tiers.iter() {
                let (width, height) = studio_api::parse_dimensions(size)
                    .unwrap_or_else(|_| panic!("{ratio} {tier} 的 {size} 解析不了"))
                    .expect("表里的尺寸不能是 auto");
                assert!(
                    width % 16 == 0 && height % 16 == 0,
                    "{ratio} {tier} {size} 不是 16 的倍数"
                );
            }
        }
        for (ratio, tiers) in ZHIPU_ROWS.iter() {
            for (tier, size) in tiers.iter() {
                let (width, height) = studio_api::parse_dimensions(size).unwrap().unwrap();
                assert!(
                    width % 32 == 0 && height % 32 == 0,
                    "{ratio} {tier} {size} 不是 32 的倍数"
                );
                assert!(
                    u64::from(width) * u64::from(height) <= 1 << 22,
                    "{ratio} {tier} {size} 超过 2^22 像素"
                );
            }
        }
    }
}
