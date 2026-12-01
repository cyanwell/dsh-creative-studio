//! ComfyUI **用户自定义工作流**：JSON 校验 / 占位符注入 / 比例→桶尺寸。
//!
//! 照 dsh-image-gen 的 src/comfyui-workflow.ts（224 行）。占位符语法、桶尺寸表、
//! 「必须含 prompt 占位符」「图像输入按节点顺序一一对应」这些语义**都以 TS 为准**，
//! 不在这里另发明一套。
//!
//! # 和 comfy_service.rs / danfang.rs 的分工（三套语义，别混用）
//!
//! - danfang.rs：**硬编码**的节点图（丹房固定那套）。参数是结构体字段，
//!   没有占位符概念，也不吃用户 JSON。
//! - comfy_service.rs 的 SelectedWorkflow：用户工作流走**显式绑定**
//!   PromptBinding { node_id, input_name }，注入时把整段提示词**覆写**到那个输入。
//!   它没有 seed / width / height / image 的注入（ComfyPromptReceipt.seed 的注释
//!   明写「自定义工作流没有 seed 概念」），也不做工作流结构校验。
//! - **本模块**：TS 那套「工作流 JSON 文本里写 {{prompt}}」，注入时扫描替换。
//!
//! 两套并存不是重复：绑定那套适合「工作流是别人给的、一个字段都不想动」，
//! 占位符那套适合「一个工作流要注入多处（正/负提示词、seed、尺寸、输入图）」。
//! 要不要合并、怎么合并见文末。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fmt;

/// 注入点。名字和 TS 的 COMFYUI_*_PLACEHOLDER 一一对应。
pub const PROMPT_PLACEHOLDER: &str = "{{prompt}}";
pub const SEED_PLACEHOLDER: &str = "{{seed}}";
pub const IMAGE_PLACEHOLDER: &str = "{{image}}";
pub const WIDTH_PLACEHOLDER: &str = "{{width}}";
pub const HEIGHT_PLACEHOLDER: &str = "{{height}}";

/// 早期版本的百分号写法，TS 仍然接受（comfyui-workflow.ts:66-69）。照抄，不放宽。
pub const LEGACY_PROMPT_PLACEHOLDER: &str = "%prompt%";
pub const LEGACY_SEED_PLACEHOLDER: &str = "%seed%";
pub const LEGACY_IMAGE_PLACEHOLDER: &str = "%image%";

/// 照 shared.ts:626 的 MAX_COMFYUI_WORKFLOW_BYTES。
///
/// ★ 为什么限制在 5 MB：API 格式的工作流是纯文本图，正常几百 KB。
///   超过 5 MB 几乎一定是导成了 UI 工程（带缩略图 / 整图 base64），那种文件本来也不可能
///   当 API 图用，早拒比等 POST 到 ComfyUI 再被拒更省事。
pub const MAX_WORKFLOW_BYTES: usize = 5 * 1024 * 1024;

/// 像素尺寸。u32：ComfyUI 的 latent 宽高是整数，没有负数和半像素。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// 没给尺寸时 width / height 占位符用的值（照 TS 的 COMFYUI_DEFAULT_SIZE）。
pub const DEFAULT_SIZE: Size = Size { width: 1024, height: 1024 };

/// 比例 → 桶尺寸：约一百万像素、边长为 64 的倍数，即 SDXL / Flux 这类模型训练过的桶。
///
/// ★ 为什么是 64 而不是 32：丹方那边（comfy_service::check_dimension）是「用户随手拖的
///   数字就近吸附到 32」；这里是「模型训练时的固定桶」，差一个桶就会明显糊。
///   两条规则服务两种输入，不要合并成一条 —— 合并后要么桶不再对齐，要么拖动的手感变了。
///
/// 顺序照 TS（comfyui-workflow.ts:17-28），逐条可并排对照。
pub const RATIO_SIZES: &[(&str, Size)] = &[
    ("1:1", Size { width: 1024, height: 1024 }),
    ("4:3", Size { width: 1152, height: 896 }),
    ("3:4", Size { width: 896, height: 1152 }),
    ("3:2", Size { width: 1216, height: 832 }),
    ("2:3", Size { width: 832, height: 1216 }),
    ("5:4", Size { width: 1088, height: 896 }),
    ("4:5", Size { width: 896, height: 1088 }),
    ("16:9", Size { width: 1344, height: 768 }),
    ("9:16", Size { width: 768, height: 1344 }),
    ("21:9", Size { width: 1536, height: 640 }),
];

/// 查比例桶。表里没有就 None —— 由调用方决定报错还是回落，不在这一层替它猜。
pub fn bucket_for_ratio(ratio: &str) -> Option<Size> {
    let wanted = ratio.trim();
    RATIO_SIZES
        .iter()
        .find(|(key, _)| *key == wanted)
        .map(|(_, size)| *size)
}

/// 这次要用的画幅：精确 WIDTHxHEIGHT 优先，其次比例桶，都没有就 None。
///
/// 照 TS 的 comfyUIRequestedSize（:36-52）：size 比 aspect_ratio 优先，
/// 因为精确尺寸是「我就画这么大」，比例只是「大致比例」。
pub fn requested_size(
    size: Option<&str>,
    aspect_ratio: Option<&str>,
) -> Result<Option<Size>, WorkflowErrors> {
    if let Some(raw) = size {
        let Some((width, height)) = parse_exact_size(raw) else {
            return Err(WorkflowErrors::one(WorkflowIssue::global(format!(
                "尺寸「{raw}」格式不对：要写成 宽x高（例如 1024x1024），两个边各自在 64 到 8192 之间"
            ))));
        };
        if !in_edge_range(width) || !in_edge_range(height) {
            return Err(WorkflowErrors::one(WorkflowIssue::global(format!(
                "尺寸「{raw}」超出范围：两个边各自必须在 64 到 8192 之间"
            ))));
        }
        return Ok(Some(Size { width, height }));
    }
    if let Some(raw) = aspect_ratio {
        let Some(bucket) = bucket_for_ratio(raw) else {
            let supported = RATIO_SIZES
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>()
                .join("、");
            return Err(WorkflowErrors::one(WorkflowIssue::global(format!(
                "不支持的比例「{raw}」；可用的是 {supported}，或者直接给精确尺寸 宽x高"
            ))));
        };
        return Ok(Some(bucket));
    }
    Ok(None)
}

/// TS 的正则是 ^(\d+)\s*[x*×]\s*(\d+)$。这里手写拆：只有两段、两边都是纯数字。
/// 不用正则库只是因为这一处不值得加一个依赖。
fn parse_exact_size(raw: &str) -> Option<(u32, u32)> {
    let text = raw.trim();
    let mut parts = text.split(|c: char| c == 'x' || c == 'X' || c == '*' || c == '×');
    let left = parts.next()?.trim();
    let right = parts.next()?.trim();
    if parts.next().is_some() {
        return None;
    }
    if !is_digits(left) || !is_digits(right) {
        return None;
    }
    Some((left.parse().ok()?, right.parse().ok()?))
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn in_edge_range(edge: u32) -> bool {
    (64..=8192).contains(&edge)
}

/// 一条「哪儿不对」。全局问题（文件为空 / JSON 坏 / 太大）node 与 field 都是 None。
///
/// ★ 为什么带 node 和 field 而不是只给一句话：工作流是用户从 ComfyUI 导出的，
///   他不知道「第几个节点」叫什么，只知道界面上那张卡的标题。报出节点 id 和
///   字段路径（例如 inputs.model）他才能顺着 ComfyUI 的连线找过去。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowIssue {
    pub node: Option<String>,
    pub field: Option<String>,
    pub message: String,
}

impl WorkflowIssue {
    pub fn global(message: impl Into<String>) -> Self {
        Self { node: None, field: None, message: message.into() }
    }

    pub fn at_node(node: &str, message: impl Into<String>) -> Self {
        Self { node: Some(node.to_owned()), field: None, message: message.into() }
    }

    pub fn at_field(node: &str, field: &str, message: impl Into<String>) -> Self {
        Self {
            node: Some(node.to_owned()),
            field: Some(field.to_owned()),
            message: message.into(),
        }
    }
}

impl fmt::Display for WorkflowIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.node, &self.field) {
            (Some(node), Some(field)) => write!(f, "节点「{node}」的 {field}：{}", self.message),
            (Some(node), None) => write!(f, "节点「{node}」：{}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

/// 一次校验可能同时发现多处问题，所以错误是**一组**而不是一个。
///
/// ★ 为什么不做 fail-fast：用户改工作流是改一处再导一次。一次只报第一条，
///   他就得来回导五遍。全报出来，他一次改完。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowErrors(pub Vec<WorkflowIssue>);

impl WorkflowErrors {
    pub fn one(issue: WorkflowIssue) -> Self {
        Self(vec![issue])
    }

    pub fn issues(&self) -> &[WorkflowIssue] {
        &self.0
    }
}

impl fmt::Display for WorkflowErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let joined = self
            .0
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("；");
        f.write_str(&joined)
    }
}

impl std::error::Error for WorkflowErrors {}

/// 校验通过之后才知道的事 —— 也就是 TS 的 comfyUIWorkflowSlots，
/// 只是顺手在同一次遍历里算出来，省一次解析。
#[derive(Clone, Debug)]
pub struct ValidatedWorkflow {
    /// 解析后的节点图（顶层是「节点 id → 节点」）。
    pub graph: Value,
    /// 含 prompt 占位符的字符串位置数。校验保证 ≥ 1。
    pub prompt_slots: usize,
    /// inputs.image 整值就是 image 占位符的节点 id，**按 ComfyUI 的节点顺序**。
    /// 注入时源图按这个顺序各占一个。
    pub image_slots: Vec<String>,
    /// 是否用到 width / height 占位符；没用到就不必给尺寸。
    pub uses_size: bool,
    /// 不阻断使用、但值得说的（例如占位符大小写写错了）。
    pub warnings: Vec<WorkflowIssue>,
}

/// 校验一份 API 格式工作流。json 是文件原文。
///
/// 通过时返回解析结果和槽位信息；不通过时返回**全部**问题。
pub fn validate(json: &str) -> Result<ValidatedWorkflow, WorkflowErrors> {
    if json.trim().is_empty() {
        return Err(WorkflowErrors::one(WorkflowIssue::global(
            "工作流为空：请先在设置里导入 ComfyUI 的 API 格式 JSON（Save (API Format)）",
        )));
    }
    // TS 用 TextEncoder 的字节数比较；Rust 的 str::len 就是 UTF-8 字节数，口径一致。
    if json.len() > MAX_WORKFLOW_BYTES {
        return Err(WorkflowErrors::one(WorkflowIssue::global(format!(
            "工作流文件有 {} 字节，超过 5 MB 上限；这多半是导成了 UI 工程而不是 API 格式",
            json.len()
        ))));
    }
    let graph: Value = serde_json::from_str(json).map_err(|error| {
        // serde_json 的错误自带行列号，直接带上：用户拿它回编辑器能一步跳过去。
        WorkflowErrors::one(WorkflowIssue::global(format!(
            "工作流不是合法 JSON（第 {} 行第 {} 列）：{}",
            error.line(),
            error.column(),
            error
        )))
    })?;
    // 用借用而不是 let Value::Object(nodes) = graph：后者在 else 分支里 graph 已经被移走，
    // 就拿不到 json_kind 给人看「现在是什么类型」了。
    let Some(nodes) = graph.as_object() else {
        return Err(WorkflowErrors::one(WorkflowIssue::global(format!(
            "工作流顶层必须是 JSON 对象（「节点 id → 节点」的映射），现在是{}",
            json_kind(&graph)
        ))));
    };
    if nodes.is_empty() {
        return Err(WorkflowErrors::one(WorkflowIssue::global(
            "工作流里没有任何节点",
        )));
    }
    // UI 工程格式的特征：顶层直接是 nodes / links 两个数组。API 格式的节点 id 是数字，
    // 不会撞这两个名字。这一条比 TS 多，但它是用户最常踩的坑（导出时选错菜单）。
    if nodes.get("nodes").is_some_and(Value::is_array)
        && nodes.get("links").is_some_and(Value::is_array)
    {
        return Err(WorkflowErrors::one(WorkflowIssue::global(
            "这个 JSON 是 ComfyUI 的 UI 工程格式（顶层有 nodes / links 数组），不是 API 格式；请在 ComfyUI 里用「Save (API Format)」重新导出",
        )));
    }

    let ids: BTreeSet<&str> = nodes.keys().map(String::as_str).collect();
    let mut issues: Vec<WorkflowIssue> = Vec::new();
    let mut warnings: Vec<WorkflowIssue> = Vec::new();
    let mut seen_placeholders: BTreeSet<(String, String)> = BTreeSet::new();
    let mut prompt_slots = 0usize;
    let mut uses_size = false;

    for (node_id, node) in nodes {
        let Some(object) = node.as_object() else {
            issues.push(WorkflowIssue::at_node(
                node_id,
                format!("节点必须是 JSON 对象，现在是一个{}", json_kind(node)),
            ));
            continue;
        };
        match object.get("class_type") {
            Some(Value::String(name)) if !name.trim().is_empty() => {}
            Some(_) => issues.push(WorkflowIssue::at_field(
                node_id,
                "class_type",
                "必须是非空字符串（ComfyUI 靠它决定跑哪个类）",
            )),
            None => issues.push(WorkflowIssue::at_field(
                node_id,
                "class_type",
                "缺 class_type —— API 格式的每个节点都有它，没有就无法执行",
            )),
        }
        let inputs = match object.get("inputs") {
            Some(Value::Object(map)) => Some(map),
            Some(other) => {
                issues.push(WorkflowIssue::at_field(
                    node_id,
                    "inputs",
                    format!("必须是 JSON 对象，现在是一个{}", json_kind(other)),
                ));
                None
            }
            None => {
                issues.push(WorkflowIssue::at_field(
                    node_id,
                    "inputs",
                    "缺 inputs（API 格式里每个节点都有，可以是空对象）",
                ));
                None
            }
        };
        let Some(inputs) = inputs else { continue };
        for (key, value) in inputs {
            // 连线形状是 [节点id, 输出序号]；指向不存在的节点，ComfyUI 必然拒。
            if let Some(target) = wire_target(value) {
                if !ids.contains(target) {
                    issues.push(WorkflowIssue::at_field(
                        node_id,
                        &format!("inputs.{key}"),
                        format!("连线指向节点「{target}」，但工作流里没有这个节点"),
                    ));
                }
            }
            scan_placeholders(
                value,
                node_id,
                &mut prompt_slots,
                &mut uses_size,
                &mut warnings,
                &mut seen_placeholders,
            );
        }
    }

    // ★ 这条话术是任务明写的：「找不到占位符时不要静默放过」。
    //   没有它，用户会拿到一张与提示词无关的图，还以为提示词生效了。
    if prompt_slots == 0 {
        issues.push(WorkflowIssue::global(format!(
            "这个工作流没有 {PROMPT_PLACEHOLDER} 占位符，提示词不会生效；请把要注入的那段文字改成 {PROMPT_PLACEHOLDER}（旧写法 {LEGACY_PROMPT_PLACEHOLDER} 也认）"
        )));
    }

    if !issues.is_empty() {
        return Err(WorkflowErrors(issues));
    }

    // image 槽位要按节点顺序排，不能按 BTreeMap 的字典序（那会得到 1,10,12,2…）。
    let mut image_slots = Vec::new();
    for node_id in ordered_node_ids(nodes) {
        let Some(inputs) = nodes
            .get(&node_id)
            .and_then(|node| node.get("inputs"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        if inputs.get("image").is_some_and(is_image_placeholder) {
            image_slots.push(node_id);
        }
    }

    Ok(ValidatedWorkflow {
        graph,
        prompt_slots,
        image_slots,
        uses_size,
        warnings,
    })
}

/// 注入用的实际值。
#[derive(Clone, Debug)]
pub struct Injection {
    pub prompt: String,
    pub seed: u64,
    /// 源图在 ComfyUI input 目录里的文件名，按节点顺序各占一个 image 占位符。
    pub images: Vec<String>,
    /// None 表示用 DEFAULT_SIZE（照 TS 的 size ?? COMFYUI_DEFAULT_SIZE）。
    pub size: Option<Size>,
}

/// 这段工作流用不用占位符？
///
/// 判据：正文里出现**任意一个**占位符（含旧式 %prompt% 那一套）就算。
///
/// 为什么需要它：ComfyUI 的工作流有两种写法 ——「占位符」与「固定节点」。
/// 前者必须走 `prepare`（替换 + 槽位校验），后者必须走「改某个节点的某个 input」。
/// 拿错路子的后果是**提示词根本没被替换**：ComfyUI 把字面量 "{{prompt}}" 当提示词
/// 跑出一张莫名其妙的东西，而界面上一切正常。
///
/// 用「出现过任意占位符」而不是「有 {{prompt}} 就行」，是因为一个工作流可能只用了
/// {{seed}} 或 {{image}} —— 那同样属于占位符风格，同样不能被当成固定节点。
pub fn uses_placeholders(json: &str) -> bool {
    [
        PROMPT_PLACEHOLDER,
        SEED_PLACEHOLDER,
        IMAGE_PLACEHOLDER,
        WIDTH_PLACEHOLDER,
        HEIGHT_PLACEHOLDER,
        LEGACY_PROMPT_PLACEHOLDER,
        LEGACY_SEED_PLACEHOLDER,
        LEGACY_IMAGE_PLACEHOLDER,
    ]
    .iter()
    .any(|placeholder| json.contains(placeholder))
}

/// 把值填进工作流，返回**新**的节点图。原 JSON 字符串不动。
///
/// 语义逐条照 TS 的 prepareComfyUIWorkflow：
/// - prompt / seed / width / height 在**任意字符串内部**替换（工作流把它们嵌在长句里也照样生效）；
/// - 整值恰好是 seed / width / height 占位符时变成 **number**（ComfyUI 的 KSampler.seed
///   只收整数，给字符串会被拒）；
/// - image **只**认 inputs.image 且整值等于占位符，按节点顺序分配，数量必须与源图一一对应。
pub fn prepare(json: &str, injection: &Injection) -> Result<Value, WorkflowErrors> {
    let validated = validate(json)?;
    let slot_count = validated.image_slots.len();
    let source_count = injection.images.len();

    // 照 TS 的 assertImageCount：两边都得有，而且一样多。
    // 少给一张会让 ComfyUI 拿上一批的残留文件名跑，多给一张则静默丢掉 —— 两种都不该放过。
    let count_problem = if source_count == 0 && slot_count > 0 {
        Some(format!(
            "工作流有 {slot_count} 个 {IMAGE_PLACEHOLDER} 图像输入（节点 {}），但这次没有给任何源图",
            validated.image_slots.join("、")
        ))
    } else if source_count > 0 && slot_count == 0 {
        Some(format!(
            "工作流里没有 {IMAGE_PLACEHOLDER} 图像输入（要 inputs.image 整值等于它），这次却给了 {source_count} 张源图"
        ))
    } else if source_count != slot_count {
        Some(format!(
            "工作流有 {slot_count} 个 {IMAGE_PLACEHOLDER} 输入，这次给了 {source_count} 张源图；必须一样多（按节点顺序各占一个）"
        ))
    } else {
        None
    };
    if let Some(message) = count_problem {
        return Err(WorkflowErrors::one(WorkflowIssue::global(message)));
    }

    let ctx = InjectCtx {
        prompt: &injection.prompt,
        seed: injection.seed,
        size: injection.size.unwrap_or(DEFAULT_SIZE),
    };
    let mut graph = validated.graph;
    let mut stats = InjectStats::default();
    // 只注入 inputs：class_type 之类的字段是有含义的标识，不该被用户提示词改掉。
    if let Some(nodes) = graph.as_object_mut() {
        for node in nodes.values_mut() {
            if let Some(inputs) = node.get_mut("inputs") {
                inject_value(inputs, &ctx, &mut stats);
            }
        }
        // 注入不碰 image 占位符（它不在 INLINE_TOKENS 里），所以这里还是占位符，直接覆盖。
        for (index, node_id) in validated.image_slots.iter().enumerate() {
            if let Some(inputs) = nodes
                .get_mut(node_id)
                .and_then(|node| node.get_mut("inputs"))
                .and_then(Value::as_object_mut)
            {
                inputs.insert(
                    "image".to_owned(),
                    Value::String(injection.images[index].clone()),
                );
            }
        }
    }
    // prompt_slots 已被 validate 保证 ≥ 1；这里再对一次是防「校验改了、注入没跟上」的回归。
    debug_assert_eq!(stats.prompt_strings, validated.prompt_slots);
    Ok(graph)
}

/// 随机种子，范围与 ComfyUI 采样器一致（32 位无符号）。
///
/// ★ 照 danfang.rs:57-61 的做法用 Uuid 取低位，而不是引 rand：
///   同一次会话里两处随机种子要能被同一种方式复现，多一个依赖还多一份版本同步。
pub fn random_seed() -> u64 {
    (uuid::Uuid::new_v4().as_u128() % 0x1_0000_0000) as u64
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Prompt,
    Seed,
    Width,
    Height,
}

const INLINE_TOKENS: &[(&str, Token)] = &[
    (PROMPT_PLACEHOLDER, Token::Prompt),
    (LEGACY_PROMPT_PLACEHOLDER, Token::Prompt),
    (SEED_PLACEHOLDER, Token::Seed),
    (LEGACY_SEED_PLACEHOLDER, Token::Seed),
    (WIDTH_PLACEHOLDER, Token::Width),
    (HEIGHT_PLACEHOLDER, Token::Height),
];

struct InjectCtx<'a> {
    prompt: &'a str,
    seed: u64,
    size: Size,
}

#[derive(Default)]
struct InjectStats {
    prompt_strings: usize,
}

fn inject_value(value: &mut Value, ctx: &InjectCtx<'_>, stats: &mut InjectStats) {
    match value {
        Value::String(text) => {
            // 先判「整值是不是数值占位符」再替换：反过来的话，用户提示词恰好是
            // seed 占位符时会被当成种子（TS 就有这个毛病，见测试 prompt_containing_braces_is_never_rescanned）。
            if let Some(number) = exact_number_value(text, ctx) {
                *value = number;
                return;
            }
            *text = rewrite_inline(text, ctx, stats);
        }
        Value::Array(items) => {
            for item in items {
                inject_value(item, ctx, stats);
            }
        }
        Value::Object(map) => {
            for child in map.values_mut() {
                inject_value(child, ctx, stats);
            }
        }
        _ => {}
    }
}

fn exact_number_value(text: &str, ctx: &InjectCtx<'_>) -> Option<Value> {
    if text == SEED_PLACEHOLDER || text == LEGACY_SEED_PLACEHOLDER {
        return Some(Value::from(ctx.seed));
    }
    if text == WIDTH_PLACEHOLDER {
        return Some(Value::from(ctx.size.width));
    }
    if text == HEIGHT_PLACEHOLDER {
        return Some(Value::from(ctx.size.height));
    }
    None
}

/// 单遍扫描：从左到右找最近的一个占位符，替换后**跳过插入的文本**。
///
/// ★ 这就是「转义」的实现方式。插入的提示词里若有花括号占位符，它已经在 out 里了，
///   不会再被当作占位符扫第二遍 —— 用户写什么就原样出去。
fn rewrite_inline(text: &str, ctx: &InjectCtx<'_>, stats: &mut InjectStats) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut used_prompt = false;
    loop {
        let mut hit: Option<(usize, &str, Token)> = None;
        // 解构引用：不解的话 needle 会是 &&str，rest.find 就匹配不上。
        for &(needle, token) in INLINE_TOKENS {
            if let Some(position) = rest.find(needle) {
                let better = match &hit {
                    Some((best, _, _)) => position < *best,
                    None => true,
                };
                if better {
                    hit = Some((position, needle, token));
                }
            }
        }
        let Some((position, needle, token)) = hit else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..position]);
        match token {
            Token::Prompt => {
                out.push_str(ctx.prompt);
                used_prompt = true;
            }
            Token::Seed => out.push_str(&ctx.seed.to_string()),
            Token::Width => out.push_str(&ctx.size.width.to_string()),
            Token::Height => out.push_str(&ctx.size.height.to_string()),
        }
        rest = &rest[position + needle.len()..];
    }
    // 计数口径照 TS：每个「含 prompt 占位符的字符串」算一次，不按出现次数。
    if used_prompt {
        stats.prompt_strings += 1;
    }
    out
}

/// 扫一个 inputs 值，收集审计信息。
///
/// ★ 只扫 inputs（不扫 class_type 之类）：注入也只发生在 inputs，
///   两边口径必须一致，否则会出现「校验说用了 width，注入却没替换」的错位。
fn scan_placeholders(
    value: &Value,
    node_id: &str,
    prompt_slots: &mut usize,
    uses_size: &mut bool,
    warnings: &mut Vec<WorkflowIssue>,
    seen: &mut BTreeSet<(String, String)>,
) {
    match value {
        Value::String(text) => {
            if text.contains(PROMPT_PLACEHOLDER) || text.contains(LEGACY_PROMPT_PLACEHOLDER) {
                *prompt_slots += 1;
            }
            if text.contains(WIDTH_PLACEHOLDER) || text.contains(HEIGHT_PLACEHOLDER) {
                *uses_size = true;
            }
            for name in unknown_placeholder_names(text) {
                let key = (node_id.to_owned(), name.clone());
                if !seen.insert(key) {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                let known = ["prompt", "seed", "image", "width", "height"].contains(&lower.as_str());
                let message = if known {
                    format!("占位符是大小写敏感的：{name} 不生效，要写成 {lower}")
                } else {
                    format!("未知占位符 {name}；能用的只有 prompt / seed / image / width / height")
                };
                warnings.push(WorkflowIssue::at_node(node_id, message));
            }
        }
        Value::Array(items) => {
            for item in items {
                scan_placeholders(item, node_id, prompt_slots, uses_size, warnings, seen);
            }
        }
        Value::Object(map) => {
            for child in map.values() {
                scan_placeholders(child, node_id, prompt_slots, uses_size, warnings, seen);
            }
        }
        _ => {}
    }
}

/// 形状是「双花括号 + 名字」且名字像标识符的，才算「一个占位符」。
///
/// ★ 为什么要这道闸：JSON 里出现双花括号完全可能只是普通文本（模板、散文里的花括号）。
///   名字限定成「长度不超过 20 的 ASCII 标识符」，才不会把 "{{a: 1}}" 这种东西误报。
fn unknown_placeholder_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = 0usize;
    while let Some(open) = text[cursor..].find("{{") {
        let inner_start = cursor + open + 2;
        let Some(close) = text[inner_start..].find("}}") else {
            break;
        };
        let inner = &text[inner_start..inner_start + close];
        if is_placeholder_name(inner) && !is_known_placeholder(inner) {
            names.push(inner.to_owned());
        }
        cursor = inner_start + close + 2;
    }
    names
}

fn is_placeholder_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 20
        && name
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'_')
}

fn is_known_placeholder(name: &str) -> bool {
    ["prompt", "seed", "image", "width", "height"].contains(&name)
}

/// 连线的形状：[节点id, 输出序号]。
///
/// ★ 未确认：极少数自定义节点可能恰好用 [字符串, 数字] 当普通参数。
///   真碰上就是一次误报（会把能跑的工作流挡下）。之所以仍然当错误处理：
///   「指向不存在的节点」这一类的误报率极低，而放过的代价是 ComfyUI 那边
///   只回一句 prompt_outputs_failed_validation，用户完全不知道该改哪。
fn wire_target(value: &Value) -> Option<&str> {
    let array = value.as_array()?;
    if array.len() != 2 {
        return None;
    }
    let target = array[0].as_str()?;
    if target.is_empty() || !array[1].is_number() {
        return None;
    }
    Some(target)
}

/// 节点 id 的「ComfyUI 顺序」：数字 id 按数值升序，非数字 id 排在后面按字典序。
///
/// ★ 为什么需要它：image 占位符的分配顺序在 TS 里是对象的插入顺序。serde_json 默认
///   用 BTreeMap，键序是字典序，会得到 1,10,12,2… —— 源图就配错节点了。
///   非数字 id 的原始先后无法还原（**未确认**实际影响），退化为字典序。
fn ordered_node_ids(nodes: &Map<String, Value>) -> Vec<String> {
    let mut ids: Vec<String> = nodes.keys().cloned().collect();
    ids.sort_by(|left, right| match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => left.cmp(right),
    });
    ids
}

fn is_image_placeholder(value: &Value) -> bool {
    matches!(value.as_str(), Some(text) if text == IMAGE_PLACEHOLDER || text == LEGACY_IMAGE_PLACEHOLDER)
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "布尔值",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn injection(prompt: &str) -> Injection {
        Injection {
            prompt: prompt.to_owned(),
            seed: 42,
            images: Vec::new(),
            size: None,
        }
    }

    fn messages(errors: &WorkflowErrors) -> String {
        errors.to_string()
    }

    // ---- 比例 → 桶尺寸 ----

    #[test]
    fn ratio_buckets_match_source_rows() {
        // 逐条对照 comfyui-workflow.ts:17-28，顺序也照抄。
        let expected: [(&str, u32, u32); 10] = [
            ("1:1", 1024, 1024),
            ("4:3", 1152, 896),
            ("3:4", 896, 1152),
            ("3:2", 1216, 832),
            ("2:3", 832, 1216),
            ("5:4", 1088, 896),
            ("4:5", 896, 1088),
            ("16:9", 1344, 768),
            ("9:16", 768, 1344),
            ("21:9", 1536, 640),
        ];
        assert_eq!(RATIO_SIZES.len(), expected.len());
        for (index, (ratio, width, height)) in expected.iter().enumerate() {
            let (key, size) = RATIO_SIZES[index];
            assert_eq!(key, *ratio);
            assert_eq!(size, Size { width: *width, height: *height }, "{ratio}");
        }
    }

    #[test]
    fn every_bucket_edge_is_a_multiple_of_64_in_range() {
        for (ratio, size) in RATIO_SIZES {
            assert_eq!(size.width % 64, 0, "{ratio} 宽不是 64 的倍数");
            assert_eq!(size.height % 64, 0, "{ratio} 高不是 64 的倍数");
            assert!(in_edge_range(size.width) && in_edge_range(size.height), "{ratio}");
        }
    }

    #[test]
    fn exact_size_accepts_x_star_and_times_with_spaces() {
        for raw in ["1024x1024", "1024X1024", "1024*1024", "1024 × 1024", "  832x1216  "] {
            assert!(requested_size(Some(raw), None).unwrap().is_some(), "{raw}");
        }
        assert_eq!(
            requested_size(Some("832x1216"), None).unwrap(),
            Some(Size { width: 832, height: 1216 })
        );
    }

    #[test]
    fn exact_size_rejects_garbage_and_out_of_range() {
        for raw in ["", "1024", "abcxdef", "1024x", "1024x1024x1024", "-1024x1024", "12x12", "9000x1024"] {
            assert!(requested_size(Some(raw), None).is_err(), "{raw} 应该被拒");
        }
    }

    #[test]
    fn unknown_ratio_lists_what_is_supported() {
        let text = messages(&requested_size(None, Some("7:3")).unwrap_err());
        assert!(text.contains("7:3"), "{text}");
        assert!(text.contains("16:9") && text.contains("21:9"), "{text}");
    }

    #[test]
    fn exact_size_wins_over_aspect_ratio() {
        // TS:36 的优先级 —— 明确给了尺寸就不查表。
        assert_eq!(
            requested_size(Some("768x1344"), Some("1:1")).unwrap(),
            Some(Size { width: 768, height: 1344 })
        );
        assert_eq!(requested_size(None, None).unwrap(), None);
    }

    // ---- 校验 ----

    #[test]
    fn empty_workflow_asks_for_an_api_export() {
        let text = messages(&validate("   ").unwrap_err());
        assert!(text.contains("工作流为空"), "{text}");
        assert!(text.contains("API"), "{text}");
    }

    #[test]
    fn invalid_json_reports_line_and_column() {
        let text = messages(&validate("{\"1\": ").unwrap_err());
        assert!(text.contains("不是合法 JSON"), "{text}");
        assert!(text.contains("行"), "{text}");
    }

    #[test]
    fn oversized_workflow_is_rejected_before_parsing() {
        // 先把内容撑过 5 MB：长度检查必须在解析之前，否则 5 MB 的坏 JSON 也要白解一遍。
        let big = format!("\"{}\"", "a".repeat(MAX_WORKFLOW_BYTES));
        let text = messages(&validate(&big).unwrap_err());
        assert!(text.contains("5 MB"), "{text}");
    }

    #[test]
    fn top_level_must_be_an_object() {
        let text = messages(&validate("[]").unwrap_err());
        assert!(text.contains("顶层必须是 JSON 对象"), "{text}");
        let text = messages(&validate("{}").unwrap_err());
        assert!(text.contains("没有任何节点"), "{text}");
    }

    #[test]
    fn ui_project_format_gets_the_api_format_hint() {
        let ui = json!({"nodes": [], "links": []}).to_string();
        let text = messages(&validate(&ui).unwrap_err());
        assert!(text.contains("UI 工程格式"), "{text}");
        assert!(text.contains("Save (API Format)"), "{text}");
    }

    #[test]
    fn missing_class_type_names_the_node_and_field() {
        let wf = json!({"5": {"inputs": {"text": "{{prompt}}"}}}).to_string();
        let errors = validate(&wf).unwrap_err();
        assert_eq!(errors.issues().len(), 1, "{errors}");
        let issue = &errors.issues()[0];
        assert_eq!(issue.node.as_deref(), Some("5"));
        assert_eq!(issue.field.as_deref(), Some("class_type"));
    }

    #[test]
    fn inputs_must_be_an_object() {
        let wf = json!({"7": {"class_type": "KSampler", "inputs": []}}).to_string();
        let text = messages(&validate(&wf).unwrap_err());
        assert!(text.contains("inputs"), "{text}");
        assert!(text.contains("对象"), "{text}");
    }

    #[test]
    fn missing_prompt_placeholder_says_the_prompt_will_not_apply() {
        let wf = json!({
            "1": {"class_type": "CLIPTextEncode", "inputs": {"text": "a photo", "clip": ["2", 0]}},
            "2": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "x.safetensors"}}
        })
        .to_string();
        let text = messages(&validate(&wf).unwrap_err());
        assert!(text.contains("没有 {{prompt}} 占位符"), "{text}");
        assert!(text.contains("提示词不会生效"), "{text}");
    }

    #[test]
    fn wire_to_a_missing_node_names_the_field() {
        let wf = json!({
            "1": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}", "clip": ["9", 0]}}
        })
        .to_string();
        let text = messages(&validate(&wf).unwrap_err());
        assert!(text.contains("inputs.clip"), "{text}");
        assert!(text.contains("「9」"), "{text}");
    }

    #[test]
    fn valid_workflow_reports_its_slots() {
        let wf = json!({
            "3": {"class_type": "KSampler", "inputs": {"seed": "{{seed}}", "positive": ["6", 0]}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}", "clip": ["1", 0]}},
            "1": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "x"}},
            "9": {"class_type": "EmptyLatentImage", "inputs": {"width": "{{width}}", "height": "{{height}}"}},
            "4": {"class_type": "LoadImage", "inputs": {"image": "{{image}}"}}
        })
        .to_string();
        let validated = validate(&wf).unwrap();
        assert_eq!(validated.prompt_slots, 1);
        assert_eq!(validated.image_slots, vec!["4".to_owned()]);
        assert!(validated.uses_size);
        assert!(validated.warnings.is_empty());
    }

    #[test]
    fn legacy_percent_placeholders_still_validate() {
        let wf = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "%prompt%"}},
            "4": {"class_type": "LoadImage", "inputs": {"image": "%image%"}}
        })
        .to_string();
        let validated = validate(&wf).unwrap();
        assert_eq!(validated.prompt_slots, 1);
        assert_eq!(validated.image_slots, vec!["4".to_owned()]);
    }

    #[test]
    fn mis_cased_placeholder_is_a_warning_not_an_error() {
        // 大小写写错的占位符不生效，但工作流本身结构没问题：
        // 这里刻意同时给一处正确的 {{prompt}}，好让 validate 通过、只留警告。
        let wf = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}} and {{Prompt}} and {{nope}}"}}
        })
        .to_string();
        let validated = validate(&wf).unwrap();
        let text = validated
            .warnings
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("；");
        assert!(text.contains("大小写敏感"), "{text}");
        assert!(text.contains("未知占位符"), "{text}");
        assert_eq!(validated.warnings.len(), 2, "{text}");
    }

    // ---- 注入 ----

    #[test]
    fn prompt_is_substituted_inside_longer_text() {
        let wf = json!({"6": {"class_type": "CLIPTextEncode", "inputs": {"text": "masterpiece, {{prompt}}, 8k"}}})
            .to_string();
        let graph = prepare(&wf, &injection("a red fox")).unwrap();
        assert_eq!(graph["6"]["inputs"]["text"], "masterpiece, a red fox, 8k");
    }

    #[test]
    fn prompt_containing_braces_is_never_rescanned() {
        // ★ 这是 TS 的坑：它先换 prompt，再在结果上跑 seed 的 replaceAll，
        //   于是这个用例在 TS 里会输出 "a 42 b"。这里必须原样保留。
        let wf = json!({"6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}}})
            .to_string();
        let graph = prepare(&wf, &injection("a {{seed}} b {{prompt}} c")).unwrap();
        assert_eq!(graph["6"]["inputs"]["text"], "a {{seed}} b {{prompt}} c");
    }

    #[test]
    fn lone_seed_placeholder_becomes_a_number() {
        // KSampler.seed 只收整数：整值占位符必须变 number，嵌在长句里才用字符串。
        let wf = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}},
            "3": {"class_type": "KSampler", "inputs": {"seed": "{{seed}}", "noise_seed": "s{{seed}}"}}
        })
        .to_string();
        let graph = prepare(&wf, &injection("p")).unwrap();
        assert!(graph["3"]["inputs"]["seed"].is_number(), "seed 必须变成 number");
        assert_eq!(graph["3"]["inputs"]["seed"], json!(42));
        assert_eq!(graph["3"]["inputs"]["noise_seed"], "s42");
    }

    #[test]
    fn width_and_height_become_numbers_and_default_to_1024() {
        let wf = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}},
            "9": {"class_type": "EmptyLatentImage", "inputs": {"width": "{{width}}", "height": "{{height}}"}}
        })
        .to_string();
        let graph = prepare(&wf, &injection("p")).unwrap();
        assert_eq!(graph["9"]["inputs"]["width"], json!(1024));
        assert_eq!(graph["9"]["inputs"]["height"], json!(1024));

        let mut sized = injection("p");
        sized.size = Some(Size { width: 1344, height: 768 });
        let graph = prepare(&wf, &sized).unwrap();
        assert_eq!(graph["9"]["inputs"]["width"], json!(1344));
        assert_eq!(graph["9"]["inputs"]["height"], json!(768));
    }

    #[test]
    fn images_fill_image_inputs_in_node_id_numeric_order() {
        // 键序故意让 "10" 排在 "2" 前：字典序会先给 "10"，数值序才是 "2" 先。
        let wf = json!({
            "10": {"class_type": "LoadImage", "inputs": {"image": "{{image}}"}},
            "2": {"class_type": "LoadImage", "inputs": {"image": "{{image}}"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}}
        })
        .to_string();
        let validated = validate(&wf).unwrap();
        assert_eq!(validated.image_slots, vec!["2".to_owned(), "10".to_owned()]);

        let mut multi = injection("p");
        multi.images = vec!["first.png".to_owned(), "second.png".to_owned()];
        let graph = prepare(&wf, &multi).unwrap();
        assert_eq!(graph["2"]["inputs"]["image"], "first.png");
        assert_eq!(graph["10"]["inputs"]["image"], "second.png");
    }

    #[test]
    fn image_count_must_match_one_to_one() {
        let wf = json!({
            "4": {"class_type": "LoadImage", "inputs": {"image": "{{image}}"}},
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}}
        })
        .to_string();
        // 有槽位、没源图
        let text = messages(&prepare(&wf, &injection("p")).unwrap_err());
        assert!(text.contains("没有给任何源图"), "{text}");

        // 槽位与源图数量不等
        let mut two = injection("p");
        two.images = vec!["a.png".to_owned(), "b.png".to_owned()];
        let text = messages(&prepare(&wf, &two).unwrap_err());
        assert!(text.contains("必须一样多"), "{text}");
    }

    #[test]
    fn source_images_without_a_slot_are_rejected() {
        let wf = json!({"6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}}})
            .to_string();
        let mut edit = injection("p");
        edit.images = vec!["a.png".to_owned()];
        let text = messages(&prepare(&wf, &edit).unwrap_err());
        assert!(text.contains("没有 {{image}} 图像输入"), "{text}");
    }

    #[test]
    fn image_placeholder_outside_inputs_image_is_left_alone() {
        // TS 也只认 inputs.image 整值：写在 text 里的 {{image}} 既不计入槽位，也不会被替换。
        let wf = json!({
            "6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}} {{image}}"}}
        })
        .to_string();
        let validated = validate(&wf).unwrap();
        assert!(validated.image_slots.is_empty());
        let graph = prepare(&wf, &injection("p")).unwrap();
        assert_eq!(graph["6"]["inputs"]["text"], "p {{image}}");
    }

    #[test]
    fn prepare_rejects_a_workflow_without_any_prompt_slot() {
        let wf = json!({"6": {"class_type": "CLIPTextEncode", "inputs": {"text": "static"}}}).to_string();
        let text = messages(&prepare(&wf, &injection("p")).unwrap_err());
        assert!(text.contains("提示词不会生效"), "{text}");
    }

    #[test]
    fn class_type_is_not_rewritten_by_the_prompt() {
        let wf = json!({"6": {"class_type": "CLIPTextEncode", "inputs": {"text": "{{prompt}}"}}})
            .to_string();
        let graph = prepare(&wf, &injection("{{seed}}")).unwrap();
        assert_eq!(graph["6"]["class_type"], "CLIPTextEncode");
        assert_eq!(graph["6"]["inputs"]["text"], "{{seed}}");
    }

    #[test]
    fn random_seed_stays_inside_the_32_bit_range() {
        for _ in 0..64 {
            assert!(random_seed() <= 0xFFFF_FFFF);
        }
    }

    #[test]
    fn placeholders_are_detected_so_the_right_branch_is_taken() {
        // ★ 这条锁的是「工作流该走哪条路」这个判据本身。
        //   判错的后果不是报错，是**提示词根本没被替换**：
        //   ComfyUI 拿字面量 "{{prompt}}" 去生成，出一张莫名其妙的东西，
        //   而界面上一切正常 —— 这是最难查的一类坏。
        assert!(uses_placeholders(r#"{"6":{"inputs":{"text":"{{prompt}}"}}}"#));
        assert!(uses_placeholders(r#"{"3":{"inputs":{"seed":"{{seed}}"}}}"#));
        assert!(uses_placeholders(r#"{"1":{"inputs":{"image":"{{image}}"}}}"#));
        // 只说 width 也算 —— 占位符风格就是占位符风格。
        assert!(uses_placeholders(r#"{"5":{"inputs":{"width":"{{width}}"}}}"#));
        // 旧式 %prompt% 同样算。
        assert!(uses_placeholders(r#"{"6":{"inputs":{"text":"%prompt%"}}}"#));
    }

    #[test]
    fn a_fixed_node_workflow_is_not_mistaken_for_a_placeholder_one() {
        // 提示词写死在节点里的工作流要走 apply_prompt_binding，不能被 prepare 抢走：
        // prepare 找不到占位符会把整段文本原样留着，等于没注入。
        assert!(!uses_placeholders(r#"{"6":{"inputs":{"text":"a photo of a cat"}}}"#));
        assert!(!uses_placeholders(r#"{"6":{"inputs":{"text":""}}}"#));
    }
}
