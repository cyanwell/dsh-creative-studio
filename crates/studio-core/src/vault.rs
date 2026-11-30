//! 删除前的引用普查 —— 从 vault-registry.ts 里唯一值得独立带走的那部分。
//!
//! ## 为什么没有照搬 vault-store / vault-registry
//!
//! 那两份 TS 解决的是一类**拓扑**问题，不是一类**存储**问题：一个扁平目录
//! `vault/<key 前两位>/<sha256>.<ext>`，被**多个浏览器客户端**各自扫描、各自维护
//! 一份 `.refs.json`，谁都不能删别人还在显示的原图。于是需要内容寻址（把「同一份字节」
//! 变成「同一个文件名」）、需要 profile 登记表、需要一把按目录序列化的事务锁
//! （`inVaultTransaction` 那 30 行）。
//!
//! 我们这边的形状不一样（2026-11-30 读本仓代码确认，不是猜的）：
//!
//! 1. **没有删除路径。** 资产只有写：`write_image_asset` 落
//!    `assets/<job_id>/<asset_id>.<ext>`，再往工作区抄一份。全 crate 没有
//!    `DELETE FROM jobs`、没有删资产的入口（grep `delete` 只命中收藏表与
//!    缩略图缓存）。引用计数的 GC 是在防一个**还不存在的危险** —— 先给它写 GC，
//!    等于先养一个会算错的计数器。
//! 2. **天生不会重复。** 每次生成是新 job、新 UUID 文件名；ComfyUI 导入按
//!    `prompt_id` 幂等（`import_comfy_image` 命中已有回执就直接返回，不写第二份）。
//!    所以「同一张图存两次」基本只可能来自用户手工重复导入，省下的磁盘以 MB 计。
//! 3. **原子写已经做了。** 临时文件 + 同卷 `rename`，半截文件不会被当成成品；
//!    坏文件在本机 NTFS 上不是「得靠哈希才发现」的事 —— 图片解不出来就已经暴露。
//! 4. **内容寻址在本仓已经有位置，而且正是它该在的位置**：
//!    `comfy_service::stage_input_image` 用 `sha256_hex(bytes)[..16]` 给参考图命名、
//!    已存在就复用、再按数量+年龄剪枝。参考图是**真正会重复上传**的东西，那里去重
//!    立刻见效；而 staging 文件是可丢的、不需要引用计数 —— 给它加一层登记表，
//!    只会多一个会算错的地方。
//!
//! 所以：**不做内容寻址的原始字节保管库。** 等下面任一条成立再回来看这个判断：
//! - 出现了**删除资产**的入口（引用计数唯一的用武之地）；
//! - 同一个资产会被**多条记录**指向（项目稿引用图库图，或一张图既是成品又是参考图）；
//! - 多个 DSH 客户端/进程**共同写同一个 data 目录**（这时才真有「别人在用的图」）。
//!
//! ## 那么带走什么
//!
//! vault-registry 里与哈希无关、与 `profiles` 也无关的，是**两条删除前的判据**：
//!
//! 1. **删除前先证明没人指着它。** TS 的写法是
//!    `previouslyOwned.has(key) && !referenced.has(key)` —— 只能释放自己登记过的，
//!    释放之后还要确认全局没人再引用。
//! 2. **读到残缺的引用表，不能当成「没人引用」。** 原文（`vault-registry.ts:41-43`）：
//!    「A malformed profile can hide another browser's last reference. Never turn partial
//!    corruption into an apparently valid, smaller reference set.」一条 profile 解析失败就
//!    整体判 corrupt，宁可全都不让删。**失败要往更保守的方向塌** —— 这条比第 1 条难，
//!    因为第 1 条是「算对」，这条是「算不对的时候别动手」。
//!
//! 这两条在我们这边同样成立，只是「引用者」换成了 jobs 回执、`gallery_favorites`、
//! `projects` 里内嵌的资产引用、视频导出表…… `RefCensus` 就是它们的最小公共形状：
//! 「谁指着这个 blob」的集合，外加一个「这次普查完不完整」的开关。
//!
//! ★ **本模块未接线**：眼下没有任何调用者。它是「加删除入口」那天用的地基，
//!   不是为了给这次迁移凑一个交付物。接线方式见 `RefCensus` 的说明。

use std::collections::{BTreeMap, BTreeSet};

/// 一次删除请求的结论：哪些能真删，哪些不能删、为什么。
///
/// 拆成「计划」和「执行」两步是刻意的：计划是纯函数、可测、可先打日志再动手；
/// 执行（删文件 + 删行）留在调用方，因为那需要 db 与 fs，也可能需要回滚。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeletePlan {
    /// 可以真删的 key（已按字典序排好，便于稳定比对与测试）。
    pub deletable: Vec<String>,
    /// 不能删的 key 与原因（同样按 key 排序）。空 = 这次请求全部放行。
    pub retained: Vec<(String, Retention)>,
}

impl DeletePlan {
    pub fn is_empty(&self) -> bool {
        self.deletable.is_empty() && self.retained.is_empty()
    }
}

/// 一个 key 为什么不能删。
#[derive(Debug, PartialEq, Eq)]
pub enum Retention {
    /// 还有别的引用者指着它。删了就是「把别人在用的图删掉」—— 这正是
    /// vault-registry 要防的那件事，只是引用者从浏览器 profile 换成了别的记录。
    StillReferenced(Vec<String>),
    /// 请求方自己没登记过这个 key。它无权释放不属于自己的东西 ——
    /// TS 侧同样要求 `previouslyOwned.has(key)` 才肯动手。
    NotOwned,
    /// 没有任何引用者。**孤儿不等于可以随手删**：它更可能是「文件写成了、
    /// 回执还没落库」的那一半，或者是别人下次要认领的东西。清理由显式的 sweep 决定，
    /// 不由一次普通删除顺手带走。
    Unclaimed,
    /// 这次普查不完整，本轮一律不删。宁可留一堆该删的，也不删一个还在用的。
    CensusIncomplete,
}

/// 「谁指着哪个 blob」的引用普查。
///
/// 用法（加删除入口那天）：
/// 1. 从**所有**可能指向资产的地方建一份普查：jobs 回执里的 artifacts、
///    `gallery_favorites`、`projects` 正文、视频导出表……
/// 2. 中途任何一处读失败/解析失败，就 `mark_incomplete()` —— 不要跳过它继续加。
/// 3. `plan_delete(请求方, 想删的 key)` 拿计划；只对 `deletable` 动手。
/// 4. 想删多个 key 时**一次问完**，不要一个 key 一场事务：中间的半截状态
///    正是「A 刚释放、B 还没登记」的窗口。
#[derive(Debug, Default)]
pub struct RefCensus {
    /// 普查是否完整。false 时 `plan_delete` 一个都不放行。
    complete: bool,
    /// key -> 指着它的引用者集合。空集合不留（释放到空就整条移除，
    /// 这样 `ref_count` 不会因为残留的空集合而说谎）。
    holders: BTreeMap<String, BTreeSet<String>>,
}

impl RefCensus {
    /// 一份完整的普查。构建一开始就该是 complete，读到坏数据时再降级 ——
    /// 反过来写（先不完整、成功后才置位）会让「忘了置位」静默变成「什么都不让删」。
    pub fn new() -> Self {
        Self {
            complete: true,
            holders: BTreeMap::new(),
        }
    }

    /// 标记这片引用数据没读全。只降不升：一次不完整就是这次不完整。
    pub fn mark_incomplete(&mut self) {
        self.complete = false;
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// 登记「holder 指着 key」。返回 false = 参数不合法（空的 holder 或 key，
    /// 或者超长），调用方应当把它当成 bug 而不是正常分支。
    pub fn claim(&mut self, holder: &str, key: &str) -> bool {
        if !valid_holder(holder) || !valid_key(key) {
            return false;
        }
        self.holders
            .entry(key.to_owned())
            .or_default()
            .insert(holder.to_owned());
        true
    }

    /// 撤销「holder 指着 key」。返回 false = 这个 holder 本来就没登记过它
    /// （不是错误，是「无事可做」，与 TS 里 release 掉不存在的 key 同义）。
    pub fn release(&mut self, holder: &str, key: &str) -> bool {
        let mut now_empty = false;
        let removed = match self.holders.get_mut(key) {
            Some(holders) => {
                let removed = holders.remove(holder);
                now_empty = holders.is_empty();
                removed
            }
            None => false,
        };
        if now_empty {
            self.holders.remove(key);
        }
        removed
    }

    /// 有几个引用者指着它（0 = 没人指，含「压根没见过这个 key」）。
    pub fn ref_count(&self, key: &str) -> usize {
        self.holders.get(key).map_or(0, BTreeSet::len)
    }

    /// 谁指着它（按字典序）。0 个 = 孤儿，见 `Retention::Unclaimed` 的说明。
    pub fn holders_of(&self, key: &str) -> Vec<&str> {
        self.holders
            .get(key)
            .map(|holders| holders.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// 计划一次删除：releaser 想删这些 key，逐个给出结论。纯查询，不改普查。
    ///
    /// 判据顺序（顺序本身有意义）：
    /// 1. 普查不完整 → 全部 `CensusIncomplete`，后面的判据都不看。
    ///    先问完整性再问归属，是因为不完整时「没找到别的引用者」根本不成立。
    /// 2. 没人指向它 → `Unclaimed`（孤儿不顺手删）。
    /// 3. 指着的里面没有 releaser → `NotOwned`。
    /// 4. 只剩下 releaser 一个 → 可删。
    /// 5. 还有别人 → `StillReferenced`，列出还指着的（不含 releaser 自己）。
    pub fn plan_delete(&self, releaser: &str, keys: &[&str]) -> DeletePlan {
        let unique: BTreeSet<&str> = keys.iter().copied().collect();
        let mut plan = DeletePlan::default();
        for key in unique {
            let retention = if !self.complete {
                Retention::CensusIncomplete
            } else {
                match self.holders.get(key) {
                    None => Retention::Unclaimed,
                    Some(holders) if !holders.contains(releaser) => Retention::NotOwned,
                    Some(holders) if holders.len() == 1 => {
                        plan.deletable.push(key.to_owned());
                        continue;
                    }
                    Some(holders) => Retention::StillReferenced(
                        holders
                            .iter()
                            .filter(|holder| holder.as_str() != releaser)
                            .cloned()
                            .collect(),
                    ),
                }
            };
            plan.retained.push((key.to_owned(), retention));
        }
        plan
    }
}

/// 内容寻址的 key：64 位**小写**十六进制。
///
/// 只认小写不是洁癖：同一个内容在大小写不敏感的文件系统（Windows）上是同一个文件，
/// 在敏感的文件系统（Linux）上却是两个 —— 只要允许大写，同一份字节就会有两个 key，
/// 而「内容寻址」的全部意义就是「同内容 = 同 key」。
pub fn is_valid_content_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 按内容算 key：同样的字节 → 同一个 key。
///
/// 用仓里自带的 `crate::sha256`（离线环境没有 sha2，理由见那份文件开头）。
/// ★ 现在**没有调用者**，放在这里是因为 `comfy_service` 的 staging 已经把同一段逻辑
///   就地写了一遍（`sha256_hex(bytes)[..16]`）；将来若要统一去重入口，这里是它该落的地方。
///   不要因为有了这个函数就以为「内容寻址已经在用了」—— 没有。
pub fn content_key(bytes: &[u8]) -> String {
    crate::sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// holder 是非空的引用者标识（profile id、job id、`favorites` 这类）。限长是为了
/// 挡住「把整段 JSON 当 id 塞进来」的误用，不是为了做安全校验。
fn valid_holder(holder: &str) -> bool {
    !holder.is_empty() && holder.len() <= 128
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 256
}

#[cfg(test)]
mod tests {
    use super::{content_key, is_valid_content_key, RefCensus, Retention};

    /// 只有一个人在用时，它能删。
    #[test]
    fn the_only_holder_may_delete() {
        let mut census = RefCensus::new();
        assert!(census.claim("job-a", "asset-1"));
        let plan = census.plan_delete("job-a", &["asset-1"]);
        assert_eq!(plan.deletable, vec!["asset-1".to_string()]);
        assert!(plan.retained.is_empty(), "{:?}", plan.retained);
    }

    /// 两个人在用时，谁都不能单独删 —— 这就是 vault-registry 存在的全部理由。
    #[test]
    fn another_holders_reference_keeps_the_bytes() {
        let mut census = RefCensus::new();
        census.claim("job-a", "asset-1");
        census.claim("project-7", "asset-1");

        let plan = census.plan_delete("job-a", &["asset-1"]);
        assert!(plan.deletable.is_empty(), "{:?}", plan.deletable);
        assert_eq!(
            plan.retained,
            vec![(
                "asset-1".to_string(),
                Retention::StillReferenced(vec!["project-7".to_string()])
            )]
        );

        // 反过来同样成立：另一个也不是它一个人的。
        let other = census.plan_delete("project-7", &["asset-1"]);
        assert!(other.deletable.is_empty());
    }

    /// 释放之后，剩下的人才能删。释放要真的生效，不能只记账。
    #[test]
    fn releasing_the_other_holder_makes_it_deletable() {
        let mut census = RefCensus::new();
        census.claim("job-a", "asset-1");
        census.claim("project-7", "asset-1");
        assert!(census.release("project-7", "asset-1"));
        assert_eq!(census.ref_count("asset-1"), 1);

        let plan = census.plan_delete("job-a", &["asset-1"]);
        assert_eq!(plan.deletable, vec!["asset-1".to_string()]);
    }

    /// 没登记过的东西，连「有人指着它」都谈不上，更不能删 ——
    /// 否则任何持有 key 字符串的人都能清空别人的库。
    #[test]
    fn a_key_you_never_claimed_is_not_yours_to_delete() {
        let mut census = RefCensus::new();
        census.claim("job-a", "asset-1");
        let plan = census.plan_delete("job-b", &["asset-1"]);
        assert!(plan.deletable.is_empty());
        assert_eq!(plan.retained, vec![("asset-1".to_string(), Retention::NotOwned)]);
        // 从没出现过的 key 是孤儿，不是「你有权删」。
        assert!(!census.release("job-b", "asset-1"));
        let orphan = census.plan_delete("job-b", &["asset-never-seen"]);
        assert_eq!(
            orphan.retained,
            vec![("asset-never-seen".to_string(), Retention::Unclaimed)]
        );
    }

    /// 普查残缺时一个都不放行 —— 哪怕请求方是唯一的持有者。
    /// 这条是 vault-registry.ts:41-43 那段注释的直译：残缺不能被读成「引用更少」。
    #[test]
    fn an_incomplete_census_deletes_nothing() {
        let mut census = RefCensus::new();
        census.claim("job-a", "asset-1");
        census.claim("job-a", "asset-2");
        // job-a 确实只指着这两张；但另外某处（一次 db 查询、一个项目稿解析）失败了。
        census.mark_incomplete();

        let plan = census.plan_delete("job-a", &["asset-1", "asset-2"]);
        assert!(plan.deletable.is_empty(), "{:?}", plan.deletable);
        assert_eq!(
            plan.retained,
            vec![
                ("asset-1".to_string(), Retention::CensusIncomplete),
                ("asset-2".to_string(), Retention::CensusIncomplete),
            ]
        );
        // 不完整性不会自己恢复。
        assert!(!census.is_complete());
    }

    /// 重复的 key 只出现一次：批量删除时同一个 asset 被两个来源提到是常事。
    #[test]
    fn duplicate_requests_collapse_into_one_decision() {
        let mut census = RefCensus::new();
        census.claim("job-a", "asset-1");
        census.claim("job-a", "asset-2");
        census.claim("job-a", "asset-3");
        let plan = census.plan_delete("job-a", &["asset-2", "asset-1", "asset-2", "asset-1"]);
        assert_eq!(
            plan.deletable,
            vec!["asset-1".to_string(), "asset-2".to_string()]
        );
        assert!(plan.retained.is_empty(), "{:?}", plan.retained);
    }

    /// 空参数不登记、不制造幽灵引用者。
    #[test]
    fn empty_identifiers_are_rejected() {
        let mut census = RefCensus::new();
        assert!(!census.claim("", "asset-1"));
        assert!(!census.claim("job-a", ""));
        assert_eq!(census.ref_count("asset-1"), 0);
        assert!(census.holders_of("asset-1").is_empty());
    }

    /// 内容 key 必须与 sha256 一致，且只认小写 64 位 ——
    /// 大写变体如果也算合法，同内容就会有两个 key。
    #[test]
    fn content_keys_are_lowercase_sha256() {
        assert_eq!(
            content_key(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(content_key(b"").len(), 64);
        assert!(is_valid_content_key(&content_key(b"some bytes")));
        assert!(!is_valid_content_key(&content_key(b"abc").to_uppercase()));
        assert!(!is_valid_content_key("abc"));
        assert!(!is_valid_content_key(&"g".repeat(64)));
    }
}
