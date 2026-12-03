//! 生成图落工作区：多根发现、越界断言、原子写、删除（照 `workspace-save.ts` 转写）。
//!
//! 对照源码：`_research/dsh-image-gen-src/src/workspace-save.ts`（382 行）。
//! 各函数文档里标了行号，便于逐行核对。
//!
//! ## 为什么单独一个模块，而不是继续用 image_gen_config 里那套
//!
//! `image_gen_config::write_workspace_image` 是**单根**写法：给一个 root 就写，
//! 越界只判词法层（`workspace_image_dir`），不解析符号链接，不认多根，也没有删除。
//! TS 那一侧是同一条链路的两层：
//! - 第一层（词法）：`workspaceImageDir`（:56）拒绝绝对路径 / `..`；
//! - 第二层（真实路径）：`prepareWorkspaceImageDir`（:99）在**建目录之前**校验最近的
//!   已存在祖先、**建完之后**再校验一次 `realpath`，这样「配置里写了个指向根外的符号链接
//!   目录」也会被拦住。只有第一层时，`D:\ws\link -> D:\other` 会漏。
//!
//! 所以本模块做的是**比现有实现更完整**的那一版，而不是把单根函数再抄一遍。
//! 两份都叫 `workspace_image_name`，但语义有差异（见该函数文档），没合并。
//!
//! ## 同步而非 async
//!
//! TS 侧是 async。这里一律同步 IO：落一张图是本地几十 KB 的写，同步实现不会成为瓶颈，
//! 也免得把 tokio 的 `fs` feature 拉进 crate 的依赖面（Cargo.toml 现在只开了 `time`）。
//! 需要在 async 上下文里调用时，外面包 `tokio::task::spawn_blocking` 即可。
//! 代价：没有 `AbortSignal` 语义（TS :124 / :151-156 那段取消清理）——同步调用无法中途取消，
//! 所以这里只保留「写临时文件失败 / 改名失败 → 删临时文件」，没有「取消后删已改名文件」那一支。

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// 生成的图片文件名前缀（`image-<hex>.<ext>`，TS :40 / :161）。
pub const GENERATED_IMAGE_PREFIX: &str = "image-";

/// 生成的视频文件名前缀（`video-<hex>.<ext>`）。
pub const GENERATED_VIDEO_PREFIX: &str = "video-";

/// 生成图允许落进的工作区子目录（历史扫描用，TS :356-359）。
///
/// 空串 = 工作区根。TS 里顺序是 folder → dsh-image-gen → image → images → 根；
/// folder 由调用方动态加在最前面，所以这里只放后四个。
pub const LEGACY_IMAGE_FOLDERS: &[&str] = &["dsh-image-gen", "image", "images", ""];

/// 按附件 id 反查历史文件时要试的扩展名（TS :361）。
///
/// 注意：TS 这里**没有 svg**，而生成名和删除名校验里都有 —— 是上游的不一致，
/// 照抄不改（改成一致会让行为偏离 DSH，改不改该由 DSH 侧决定）。
pub const LEGACY_IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

/// 媒体类型 → 扩展名（TS :16-22，原生侧扩展支持 mp4/webm 视频落盘）。
///
/// svg 不在附件层存，但生成出来的 svg 仍然值得和位图放在一起（TS :9-12 的原话）。
fn extension_for_media_type(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        _ => None,
    }
}

fn prefix_for_media_type(media_type: &str) -> &'static str {
    if media_type.starts_with("video/") {
        GENERATED_VIDEO_PREFIX
    } else {
        GENERATED_IMAGE_PREFIX
    }
}

/// 一个 DSH 工作区记录（对应 TS 的 `StudioWorkspaceInfo`，:189-220）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshWorkspace {
    pub workspace_id: String,
    pub path: PathBuf,
    pub title: String,
    pub session_ids: Vec<String>,
}

// ───────────────────────────────────────────────────────────────────────────
// 错误
// ───────────────────────────────────────────────────────────────────────────

/// 工作区落盘的失败原因。
///
/// 为什么不用 `String`：这里的几种失败对调用方的含义完全不同 ——
/// `NotAllowed` 该回 403（TS image-route.ts:193-195 就是这么转的），
/// `Io` 该回 500 并保留原因，`UnsupportedMediaType` 该跳过而不算错。
/// 压成字符串就分不出该回什么了。
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("工作区子目录 '{folder}' 必须留在工作区根之内：{reason}")]
    FolderEscape { folder: String, reason: String },

    #[error("路径 '{path}' 不在任何允许的工作区内")]
    NotAllowed { path: String },

    #[error("媒体类型 '{media_type}' 没有对应的工作区扩展名")]
    UnsupportedMediaType { media_type: String },

    #[error("工作区 IO 失败（{context}）：{source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

fn io_error(context: impl Into<String>, source: std::io::Error) -> WorkspaceError {
    let context = context.into();
    // ★ os error 5（拒绝访问）在工作区这条路上有一个很具体、很常见的成因：
    //   进程跑在受限令牌下（例如被 DSH 沙箱拉起），而目标目录**关闭了 ACL 继承**，
    //   于是沙箱那个 SID 拿不到授权。
    //   原始错误只说「拒绝访问」，用户会以为是软件坏了 —— 所以这里补一句人能照着做的。
    let hint = if source.kind() == std::io::ErrorKind::PermissionDenied {
        "；该目录禁止当前进程写入。常见原因：目录关闭了 ACL 继承、不含沙箱用户的授权，或被杀毒/受控文件夹访问拦截。可在设置里把工作区改到任意可写目录。"
    } else {
        ""
    };
    WorkspaceError::Io {
        context: format!("{context}{hint}"),
        source,
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 路径：词法解析 + 包含判断（TS :60-71 的 containsPath）
// ───────────────────────────────────────────────────────────────────────────

/// 把路径变成「绝对 + 消掉 `.` / `..`」的形式，**不碰文件系统**。
///
/// 这是 Node `path.resolve()` 的等价物，也是 TS `containsPath` 的前提
/// （它拿 `path.relative()` 判包含，而 relative 只做词法）。
/// 与 `std::fs::canonicalize` 严格区分：后者会解析符号链接、会要求路径存在，
/// 而且 Windows 上会加上 `\\?\` 前缀。两层各管各的，不能混用。
fn resolve_lexical(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        // 拿不到 cwd 时退化为空路径拼接：只有在进程 cwd 已被删除时才会发生，
        // 后果是包含判断失败（更保守），不会误判为「在根内」。
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // 只在栈顶是普通段时回退；已经退到根就丢弃这个 `..`
                // （Node 的 resolve 同款行为：`C:\..` 就是 `C:\`）。
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(windows)]
fn os_str_eq(a: &OsStr, b: &OsStr) -> bool {
    // Windows 文件系统大小写不敏感，Node 的 path.win32 也按不敏感比较；
    // 用 UTF-16 敏感的 == 会把 `C:\WS` 和 `C:\ws` 判成不同根，
    // 于是同一棵树既算「在根内」又算「在根外」——安全判断必须与文件系统一致。
    a.as_encoded_bytes().eq_ignore_ascii_case(b.as_encoded_bytes())
}

#[cfg(not(windows))]
fn os_str_eq(a: &OsStr, b: &OsStr) -> bool {
    a == b
}

fn component_eq(left: Component<'_>, right: Component<'_>) -> bool {
    match (left, right) {
        (Component::Prefix(a), Component::Prefix(b)) => os_str_eq(a.as_os_str(), b.as_os_str()),
        (Component::RootDir, Component::RootDir) => true,
        (Component::CurDir, Component::CurDir) => true,
        (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(a), Component::Normal(b)) => os_str_eq(a, b),
        _ => false,
    }
}

/// `child` 是否等于 `parent` 或位于其下（**纯词法**，TS :68-71）。
///
/// 相等也算「在内」：工作区根自己就是一个合法的目标目录（folder 为空串时）。
pub fn contains_path(parent: &Path, child: &Path) -> bool {
    let parent = resolve_lexical(parent);
    let child = resolve_lexical(child);
    let mut p = parent.components();
    let mut c = child.components();
    loop {
        match (p.next(), c.next()) {
            (Some(left), Some(right)) => {
                if !component_eq(left, right) {
                    return false;
                }
            }
            // child 比 parent 先走完 → child 是 parent 的祖先（如 parent=`C:\ws\img`
            // child=`C:\ws`），不在其内。
            (Some(_), None) => return false,
            // parent 走完 → child 相等或更深。
            (None, _) => return true,
        }
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 名字与目录（TS :34-65 / :478-556 的对应物）
// ───────────────────────────────────────────────────────────────────────────

/// 生成图的文件名：`image-<digest 前 8 位>.<ext>`（TS :34-41）。
///
/// 与 `image_gen_config::workspace_image_name` 的**两处差异**（照 TS 写，不改）：
/// 1. 不足 8 位时 **补 `0` 到 8 位**（TS :39 `padEnd(8,'0')`），
///    而不是返回 None。好处：短 id 也能落盘；坏处：更宽松。
/// 2. 认 `image/svg+xml`。
///
/// ★ 同一处**隐患**（照抄，标注）：TS 不校验 digest 是不是十六进制，所以非 sha 的 id
/// （如 `abc`）会得到 `image-abc00000.png`；而删除路径的正则要求
/// `[0-9a-f]{8,}`，于是这种文件**生成得出来、删不掉**。建议调用方只传
/// `sha256:<64hex>`（`delete_image_by_attachment_id` 就要求这个格式）。
/// 生成资产的文件名：图片为 `image-<digest 前 8 位>.<ext>`，视频为 `video-<digest 前 8 位>.<ext>`。
pub fn workspace_asset_name(attachment_id: &str, media_type: &str) -> Option<String> {
    let extension = extension_for_media_type(media_type)?;
    let prefix_kind = prefix_for_media_type(media_type);
    let digest = attachment_id
        .strip_prefix("sha256:")
        .unwrap_or(attachment_id);
    let mut prefix: String = digest.chars().take(8).collect();
    while prefix.chars().count() < 8 {
        prefix.push('0');
    }
    Some(format!("{prefix_kind}{prefix}.{extension}"))
}

pub fn workspace_image_name(attachment_id: &str, media_type: &str) -> Option<String> {
    workspace_asset_name(attachment_id, media_type)
}

/// 工作区里的目标目录：root 加 folder，folder 空串即根（TS :56-65）。
///
/// 这一层**只做词法**。符号链接逃逸由 `prepare_workspace_image_dir` 的真实路径校验兜住 ——
/// 两层缺一不可，TS 的注释（:48-50）专门说了这一点。
pub fn workspace_image_dir(root: &Path, folder: &str) -> Result<PathBuf, WorkspaceError> {
    let trimmed = folder.trim();
    let dir = if trimmed.is_empty() {
        root.to_path_buf()
    } else {
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            return Err(WorkspaceError::FolderEscape {
                folder: folder.to_owned(),
                reason: "必须是相对工作区根的路径，不能是绝对路径".into(),
            });
        }
        for component in candidate.components() {
            match component {
                Component::Normal(_) | Component::CurDir => {}
                Component::ParentDir => {
                    return Err(WorkspaceError::FolderEscape {
                        folder: folder.to_owned(),
                        reason: "不能包含 ..（会跑出工作区）".into(),
                    });
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(WorkspaceError::FolderEscape {
                        folder: folder.to_owned(),
                        reason: "不能包含盘符或根目录".into(),
                    });
                }
            }
        }
        root.join(candidate)
    };
    if !contains_path(root, &dir) {
        return Err(WorkspaceError::FolderEscape {
            folder: folder.to_owned(),
            reason: "目录解析后跑出了工作区根".into(),
        });
    }
    Ok(dir)
}

/// 最近的「已存在祖先」的真实路径（含自己），TS :78-90。
///
/// 为什么要往上找：目标目录可能还不存在，`canonicalize` 会直接失败；
/// 而我们要在**创建任何东西之前**确认这条路径上的符号链接没有把人带出根外。
fn nearest_existing_real_path(dir: &Path) -> std::io::Result<PathBuf> {
    let mut probe = dir.to_path_buf();
    loop {
        match std::fs::canonicalize(&probe) {
            Ok(real) => return Ok(real),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match probe.parent() {
                    Some(parent) if parent != probe => probe = parent.to_path_buf(),
                    _ => return Err(error), // 已经到文件系统根
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn assert_inside_workspace(
    real_root: &Path,
    candidate: &Path,
    folder: &str,
) -> Result<(), WorkspaceError> {
    if contains_path(real_root, candidate) {
        return Ok(());
    }
    Err(WorkspaceError::FolderEscape {
        folder: folder.to_owned(),
        reason: format!(
            "'{}' 的真实路径落在 '{}' 之外（疑似符号链接逃逸）",
            candidate.display(),
            real_root.display()
        ),
    })
}

/// 建目录前判一次、建完再判一次真实路径，返回**真实**目录（TS :99-107）。
///
/// 两次都要判：
/// - 建之前：目标可能不存在，用「最近已存在祖先」的真实路径拦「父级是符号链接」；
/// - 建之后：目标现在存在了，`canonicalize` 才真的能给出它自己的解析结果。
///   这一支拦的是「目标本身是个符号链接」——建之前它可能刚被别人换成链接。
pub fn prepare_workspace_image_dir(root: &Path, folder: &str) -> Result<PathBuf, WorkspaceError> {
    let dir = workspace_image_dir(root, folder)?;
    let real_root = std::fs::canonicalize(resolve_lexical(root))
        .map_err(|error| io_error(format!("工作区根 '{}' 无法解析", root.display()), error))?;
    let nearest = nearest_existing_real_path(&dir)
        .map_err(|error| io_error(format!("无法解析 '{}' 的最近已存在祖先", dir.display()), error))?;
    assert_inside_workspace(&real_root, &nearest, folder)?;
    std::fs::create_dir_all(&dir)
        .map_err(|error| io_error(format!("创建目录 '{}' 失败", dir.display()), error))?;
    let actual = std::fs::canonicalize(&dir)
        .map_err(|error| io_error(format!("无法解析新建目录 '{}'", dir.display()), error))?;
    assert_inside_workspace(&real_root, &actual, folder)?;
    Ok(actual)
}

// ───────────────────────────────────────────────────────────────────────────
// 原子写（TS :110-158）
// ───────────────────────────────────────────────────────────────────────────

/// 把一份字节写到工作区，返回写成的绝对路径（TS :127-158）。
///
/// 原子性：先写同目录下的隐藏临时文件，再 `rename` 到目标名。
/// 中途崩了只在最终名之外留一个 `.tmp`，不会出现「半张图占着正式文件名」——
/// 那个状态最坏：缩略图能读、完整解码失败，而且下次重试会覆盖不覆盖都不对。
///
/// 为什么临时文件必须是同目录而不是系统临时目录：`rename` 只在**同一个卷**内是原子的；
/// 跨卷会退化成复制+删除，半截文件的问题原样回来了。
///
/// 与 TS 的**一处差异**（有意）：TS 最后返回的是词法目录拼出来的路径（:157），
/// 这里返回**真实**目录拼出来的路径。两个指向同一个文件，但后者在「根是符号链接」时
/// 也一定指得准，写进回执/数据库后删除路径不会指错。
pub fn save_image_to_workspace(
    root: &Path,
    folder: &str,
    attachment_id: &str,
    media_type: &str,
    bytes: &[u8],
) -> Result<PathBuf, WorkspaceError> {
    let name = workspace_image_name(attachment_id, media_type).ok_or_else(|| {
        WorkspaceError::UnsupportedMediaType {
            media_type: media_type.to_owned(),
        }
    })?;
    let dir = prepare_workspace_image_dir(root, folder)?;
    let target = dir.join(&name);
    let staging = dir.join(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            // `create_new` = TS 的 flag 'wx'：名字撞了就失败，绝不追加进别人的文件。
            .write(true)
            .create_new(true)
            .open(&staging)?;
        file.write_all(bytes)?;
        file.flush()?;
        // 比 TS 多一步 fsync：TS 的 writeFile 也不 fsync，但既然注释里承诺「durably」，
        // 就让这个承诺在掉电时也成立（一张图几十 KB，代价可以忽略）。
        file.sync_all()
    })();

    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&staging);
        return Err(io_error(format!("写入临时文件 '{}' 失败", staging.display()), error));
    }
    // Windows 上必须先关句柄再 rename（否则共享冲突）；drop 由上面闭包结束时的析构完成，
    // 所以这里 rename 时文件已经关闭。
    if let Err(error) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_file(&staging);
        return Err(io_error(format!("改名到 '{}' 失败", target.display()), error));
    }
    Ok(target)
}

/// 以流式拷贝 + 同目录原子临时文件改名的方式把磁盘源文件（如大体积 `video/mp4` / `video/webm`）
/// 落到工作区，不受图片 64 MiB 内存读取上限限制。
pub fn save_file_to_workspace(
    root: &Path,
    folder: &str,
    attachment_id: &str,
    media_type: &str,
    source_path: &Path,
) -> Result<PathBuf, WorkspaceError> {
    let name = workspace_asset_name(attachment_id, media_type).ok_or_else(|| {
        WorkspaceError::UnsupportedMediaType {
            media_type: media_type.to_owned(),
        }
    })?;
    let dir = prepare_workspace_image_dir(root, folder)?;
    let target = dir.join(&name);
    let staging = dir.join(format!(
        ".{name}.{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));

    let copy_result = (|| -> std::io::Result<()> {
        let mut src = std::fs::File::open(source_path)?;
        let mut dst = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        std::io::copy(&mut src, &mut dst)?;
        dst.flush()?;
        dst.sync_all()
    })();

    if let Err(error) = copy_result {
        let _ = std::fs::remove_file(&staging);
        return Err(io_error(
            format!(
                "复制源文件 '{}' 到临时文件 '{}' 失败",
                source_path.display(),
                staging.display()
            ),
            error,
        ));
    }
    if let Err(error) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_file(&staging);
        return Err(io_error(format!("改名到 '{}' 失败", target.display()), error));
    }
    Ok(target)
}

// ───────────────────────────────────────────────────────────────────────────
// 多根发现（TS :163-220 及其调用点 index.ts:248 / :400-425 / :491-500）
// ───────────────────────────────────────────────────────────────────────────

/// DSH 的 `~/.dsh` 目录（TS :167 用 `USERPROFILE || HOME`）。
pub fn dsh_home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".dsh"))
}

/// DSH 记录工作区的文件：`<home>/.dsh/storages/workspace.json`（TS :169）。
pub fn dsh_workspace_json_path() -> Option<PathBuf> {
    dsh_home_dir().map(|home| home.join("storages").join("workspace.json"))
}

/// 解析 workspace.json，按 **DSH 自己的顺序**返回工作区记录。
///
/// ★ 顺序这件事不能想当然：
/// - TS 用 `Object.values()`，拿到的是 JSON 里的**插入顺序**；
/// - 这里的 `serde_json` 没开 `preserve_order`，`Map` 是 `BTreeMap`，
///   直接遍历会按 **UUID 字典序**排 —— 和 TS 的顺序无关，于是「第一个工作区」会漂。
/// - 所以优先读 `global.workspaceIds`（本机这份文件里确实有，且正是 DSH 的权威顺序），
///   它没有时才退回按对象键遍历。**未确认**：DSH 是否保证 `global.workspaceIds` 恒存在/恒全 ——
///   本机实测（2026-11-30）有 1 条，与 `tables.workspaces` 的键一致。
pub fn parse_workspace_records(json: &str) -> Vec<DshWorkspace> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(json) else {
        // TS 是 try/catch 后返回空列表（:182-184）：读不到就当没有工作区，
        // 不把「DSH 存储坏了」升级成「生成图失败」。
        return Vec::new();
    };
    let Some(table) = parsed.get("tables").and_then(|v| v.get("workspaces")) else {
        return Vec::new();
    };
    let Some(object) = table.as_object() else {
        return Vec::new();
    };
    let order: Vec<String> = parsed
        .get("global")
        .and_then(|v| v.get("workspaceIds"))
        .and_then(|v| v.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut records = Vec::with_capacity(object.len());
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for id in &order {
        if let Some(record) = workspace_record(id, object.get(id.as_str())) {
            seen.insert(id.as_str());
            records.push(record);
        }
    }
    for (id, raw) in object {
        if seen.contains(id.as_str()) {
            continue;
        }
        if let Some(record) = workspace_record(id, Some(raw)) {
            records.push(record);
        }
    }
    records
}

fn workspace_record(id: &str, raw: Option<&serde_json::Value>) -> Option<DshWorkspace> {
    let raw = raw?;
    let path = raw.get("path")?.as_str()?.trim();
    if path.is_empty() {
        return None; // TS :202-203：空路径直接跳过
    }
    let path_buf = PathBuf::from(path);
    let title = raw
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        // TS :204-206：没标题就用目录名，而不是留空 —— 界面上空标题等于看不见这个工作区。
        .unwrap_or_else(|| {
            path_buf
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_owned())
        });
    let session_ids = raw
        .get("sessionIds")
        .and_then(|v| v.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Some(DshWorkspace {
        workspace_id: id.to_owned(),
        path: path_buf,
        title,
        session_ids,
    })
}

/// 从指定文件读工作区记录；文件缺失 / 坏 JSON 一律返回空列表（TS :182-184）。
pub fn read_workspace_records(workspace_json: &Path) -> Vec<DshWorkspace> {
    match std::fs::read_to_string(workspace_json) {
        Ok(text) => parse_workspace_records(&text),
        Err(_) => Vec::new(),
    }
}

/// 本机 DSH 记录的全部工作区（TS `getDshWorkspacesFull`，:189）。
pub fn discover_dsh_workspaces() -> Vec<DshWorkspace> {
    dsh_workspace_json_path()
        .map(|path| read_workspace_records(&path))
        .unwrap_or_default()
}

/// 本机 DSH 记录的全部工作区路径（TS `getDshWorkspaceRoots`，:164）。
pub fn discover_dsh_workspace_roots() -> Vec<PathBuf> {
    discover_dsh_workspaces()
        .into_iter()
        .map(|workspace| workspace.path)
        .collect()
}

/// 多根集合：对应 TS 里那个跨请求存活的 `knownWorkspaceRoots`（index.ts:248）。
///
/// 为什么要有这个结构而不是一个 `Vec`：TS 那个是 `Set`，去重是语义的一部分
/// （同一个根被 add 两次不该让「第一个根」变成两个），而 `[0]` 就是默认根。
#[derive(Debug, Clone, Default)]
pub struct WorkspaceRoots {
    roots: Vec<PathBuf>,
}

impl WorkspaceRoots {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一个根，返回它是不是新加的（TS `knownWorkspaceRoots.add(...)`，index.ts:411）。
    ///
    /// 按词法规范后的路径去重：`D:\ws\` 与 `D:\ws` 是同一个根。
    pub fn remember(&mut self, root: impl Into<PathBuf>) -> bool {
        let root = root.into();
        if root.as_os_str().is_empty() {
            return false;
        }
        let normalized = resolve_lexical(&root);
        if self.roots.iter().any(|known| *known == normalized) {
            return false;
        }
        self.roots.push(normalized);
        true
    }

    pub fn as_slice(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// 默认根：已知根里的第一个，都没有才退到进程 cwd（index.ts:421 / :499）。
    pub fn default_root(&self) -> PathBuf {
        self.roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// 默认根，但允许用 DSH 发现的第一条兜底（index.ts:491 的 studio 描述路径）。
    ///
    /// ★ TS 内部本身不一致：studio 描述用 `known[0] || workspaces[0]?.path || cwd`（:491），
    /// 而生成路径用 `known[0] || cwd`（:499），少了中间一级。**未确认**是否有意 ——
    /// 从代码看更像两处独立演进的结果，不是设计。两个都提供了，调用方自己选。
    pub fn default_root_with(&self, discovered: &[PathBuf]) -> PathBuf {
        self.roots
            .first()
            .cloned()
            .or_else(|| discovered.first().cloned())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// 允许集合：已知根 ∪ 发现的根 ∪ 进程 cwd（index.ts:424）。
    ///
    /// ★ cwd 是**隐式**允许根，这条值得单独记住：它意味着「进程恰好从哪启动」会扩大可写范围。
    /// 照抄是因为删除历史文件要靠它（用户可能在 cwd 下直接生成过），但要清楚这是白名单变宽。
    pub fn allowed_roots(&self, discovered: &[PathBuf]) -> Vec<PathBuf> {
        let mut out = self.roots.clone();
        for root in discovered {
            if root.as_os_str().is_empty() {
                continue;
            }
            let normalized = resolve_lexical(root);
            if !out.contains(&normalized) {
                out.push(normalized);
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            if !out.contains(&cwd) {
                out.push(cwd);
            }
        }
        out
    }
}

// ───────────────────────────────────────────────────────────────────────────
// 越界断言（TS :222-249）
// ───────────────────────────────────────────────────────────────────────────

/// 断言 candidate 是某个允许根的真实子路径，返回它的真实路径（TS :228-249）。
///
/// 与 `contains_path` 的分工：那个是词法判（快、不碰盘），这个是**真实路径**判
/// （candidate 必须存在、符号链接被解析）。TS 用后者是因为 candidate 来自客户端
/// （image-route.ts:185-192），只做词法判的话 `D:\ws\link-root`（指向 `D:\`）能过检。
///
/// 允许根解析失败就**跳过这一条**（TS :239-241）—— 一个配错的根不该让所有合法的根都不可用。
pub fn assert_workspace_allowed(
    candidate: &Path,
    allowed: &[PathBuf],
) -> Result<PathBuf, WorkspaceError> {
    let real_candidate = std::fs::canonicalize(resolve_lexical(candidate)).map_err(|_| {
        // TS 这里是直接 throw（ENOENT 也一样），上层 image-route.ts:193 统一转 403。
        // 语义上「不存在的目录不是合法工作区」，所以不区分「不存在」和「越界」。
        WorkspaceError::NotAllowed {
            path: candidate.display().to_string(),
        }
    })?;
    for root in allowed {
        if root.as_os_str().is_empty() {
            continue;
        }
        let Ok(real_root) = std::fs::canonicalize(resolve_lexical(root)) else {
            continue;
        };
        if contains_path(&real_root, &real_candidate) {
            return Ok(real_candidate);
        }
    }
    Err(WorkspaceError::NotAllowed {
        path: candidate.display().to_string(),
    })
}

// ───────────────────────────────────────────────────────────────────────────
// 删除（TS :251-382）
// ───────────────────────────────────────────────────────────────────────────

/// 名字是否是本工作台生成的图片（TS :161 的正则）。
///
/// 这是删除的**第一道闸**，也是最关键的一道：用户自己的 `photo.jpg` 绝不能因为
/// 路径恰好传进来就被删掉。只认 `image-<8+ hex>.<ext>`。
pub fn is_generated_image_name(name: &str) -> bool {
    // 前缀与扩展名都大小写不敏感（TS 正则带 /i），所以先整体转小写再切；
    // hex 段本身就是大小写不敏感的，转小写不改变判断。
    let lower = name.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix(GENERATED_IMAGE_PREFIX) else {
        return false;
    };
    let Some((digits, extension)) = rest.split_once('.') else {
        return false;
    };
    if digits.len() < 8 || !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return false;
    }
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
    )
}

/// 按路径安全删除一张生成图（TS :259-321），返回是否真的删了。
///
/// 四道闸，顺序照 TS：
/// 1. 叶子名必须匹配生成图模式（:264-267）；
/// 2. 必须是普通文件且**不是符号链接**（:270-280）—— 否则 `link.png -> C:\Windows\...` 会被
///    `remove_file` 删掉链接（这个还好），但更糟的是 `realpath` 之后那道闸判的是链接目标；
/// 3. 真实路径的叶子名也必须是生成图模式（:283-287）—— 拦「同名硬链接/软链接指向用户文件」；
/// 4. 真实路径必须在允许根之内（:289-311），允许根**总是**包含进程 cwd（:295）。
///
/// 「文件本来就不存在」返回 `true`（:277 / :317）：对调用方来说「目标已经不在了」就是达成，
/// 不该报错让人重试。
pub fn delete_image_from_workspace(
    file_path: &Path,
    allowed: &[PathBuf],
) -> Result<bool, WorkspaceError> {
    let resolved = resolve_lexical(file_path);
    let Some(base) = resolved.file_name().and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    if !is_generated_image_name(base) {
        return Ok(false);
    }

    match std::fs::symlink_metadata(&resolved) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(io_error(
                format!("读取 '{}' 的元数据失败", resolved.display()),
                error,
            ));
        }
    }

    let real_file = match std::fs::canonicalize(&resolved) {
        Ok(real) => real,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            return Err(io_error(
                format!("无法解析 '{}' 的真实路径", resolved.display()),
                error,
            ));
        }
    };
    let real_base = real_file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if !is_generated_image_name(real_base) {
        return Ok(false);
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    for root in allowed {
        if root.as_os_str().is_empty() {
            continue;
        }
        let resolved_root = resolve_lexical(root);
        if !roots.contains(&resolved_root) {
            roots.push(resolved_root);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !roots.contains(&cwd) {
            roots.push(cwd);
        }
    }

    let mut within_allowed = false;
    for root in &roots {
        let Ok(real_root) = std::fs::canonicalize(root) else {
            continue; // 解析不了的根跳过，不影响其它根
        };
        if contains_path(&real_root, &real_file) {
            within_allowed = true;
            break;
        }
    }
    if !within_allowed {
        return Ok(false);
    }

    // 删的是**真实路径**（TS :313 `unlink(realFile)`），不是用户给的字符串 ——
    // 否则「路径里带 .. 」这类写法会让上面四道闸判的和最后删的不是同一个东西。
    match std::fs::remove_file(&real_file) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(io_error(
            format!("删除 '{}' 失败", real_file.display()),
            error,
        )),
    }
}

/// 只给了 attachmentId、没有 `savedTo` 时的历史回查删除（TS :328-382）。
///
/// 为什么要在几个目录里轮询：早期版本把图写进过 `dsh-image-gen` / `image` / `images` /
/// 根，而回执里没存路径。这是**兜底**，不是主路径 —— 主路径是 `delete_image_from_workspace`。
///
/// 返回「是否删掉了至少一个」。
pub fn delete_image_by_attachment_id(
    attachment_id: &str,
    root: Option<&Path>,
    folder: &str,
    allowed: &[PathBuf],
) -> Result<bool, WorkspaceError> {
    // 严格只认 sha256:64hex（TS :336-339）：别让一个随手拼的 id 触发一轮全目录探测。
    let digest = attachment_id
        .strip_prefix("sha256:")
        .or_else(|| attachment_id.strip_prefix("SHA256:"))
        .unwrap_or("");
    if digest.len() != 64 || !digest.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let prefix = &digest[..8];

    let mut roots: Vec<PathBuf> = Vec::new();
    match root {
        Some(root) if !root.as_os_str().is_empty() => {
            roots.push(resolve_lexical(root));
        }
        _ => {
            for candidate in allowed {
                if candidate.as_os_str().is_empty() {
                    continue;
                }
                let normalized = resolve_lexical(candidate);
                if !roots.contains(&normalized) {
                    roots.push(normalized);
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if !roots.contains(&cwd) {
            roots.push(cwd);
        }
    }

    let mut dirs: Vec<&str> = Vec::new();
    let trimmed_folder = folder.trim();
    if !trimmed_folder.is_empty() {
        dirs.push(trimmed_folder);
    }
    dirs.extend_from_slice(LEGACY_IMAGE_FOLDERS);

    let mut deleted = false;
    for root in &roots {
        for dir in &dirs {
            for extension in LEGACY_IMAGE_EXTENSIONS {
                let target = if dir.is_empty() {
                    root.join(format!("image-{prefix}.{extension}"))
                } else {
                    root.join(dir).join(format!("image-{prefix}.{extension}"))
                };
                let Ok(metadata) = std::fs::symlink_metadata(&target) else {
                    continue; // 不存在就下一个（TS :374-376 的 catch）
                };
                if metadata.is_file() && !metadata.file_type().is_symlink() {
                    // 复用同一套闸：扫描出来的路径不能比外部传入的路径更可信。
                    if delete_image_from_workspace(&target, &roots)? {
                        deleted = true;
                    }
                }
            }
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "studio-ws-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("建测试临时目录");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn image_name_follows_dsh_padding_and_svg() {
        let id = "sha256:1a2b3c4d5e6f708192a3b4c5d6e7f80123456789abcdef0123456789abcdef01";
        assert_eq!(
            workspace_image_name(id, "image/png").as_deref(),
            Some("image-1a2b3c4d.png")
        );
        // 不足 8 位补 0（TS :39 padEnd），不是像 image_gen_config 那版一样返回 None。
        assert_eq!(
            workspace_image_name("abc", "image/png").as_deref(),
            Some("image-abc00000.png")
        );
        assert_eq!(
            workspace_image_name(id, "image/svg+xml").as_deref(),
            Some("image-1a2b3c4d.svg")
        );
        assert_eq!(workspace_image_name(id, "image/avif"), None);
    }

    #[test]
    fn generated_name_pattern_is_strict() {
        assert!(is_generated_image_name("image-0123abcd.png"));
        assert!(is_generated_image_name("image-0123456789.jpeg"));
        assert!(is_generated_image_name("IMAGE-0123ABCD.WEBP"));
        assert!(!is_generated_image_name("image-0123abcd.txt"));
        // 少于 8 位 hex 不算 —— 这一条挡的是「凑巧叫 image- 的用户文件」。
        assert!(!is_generated_image_name("image-0123.png"));
        assert!(!is_generated_image_name("photo.jpg"));
        assert!(!is_generated_image_name("image-0123abcd"));
        assert!(!is_generated_image_name(""));
    }

    #[test]
    fn contains_path_rejects_traversal_and_siblings() {
        let root = Path::new("C:/ws");
        assert!(contains_path(root, Path::new("C:/ws")));
        assert!(contains_path(root, Path::new("C:/ws/dsh-image-gen")));
        assert!(contains_path(root, Path::new("C:/ws/a/b/../c")));
        assert!(!contains_path(root, Path::new("C:/ws/../etc")));
        assert!(!contains_path(root, Path::new("C:/wsx")));
        assert!(!contains_path(root, Path::new("C:/")));
        assert!(!contains_path(Path::new("C:/ws/img"), Path::new("C:/ws")));
    }

    #[test]
    fn workspace_image_dir_allows_nested_and_rejects_escape() {
        let root = Path::new("C:/ws");
        assert_eq!(
            workspace_image_dir(root, "dsh-image-gen").unwrap(),
            PathBuf::from("C:/ws/dsh-image-gen")
        );
        assert_eq!(
            workspace_image_dir(root, "  ").unwrap(),
            PathBuf::from("C:/ws")
        );
        assert_eq!(
            workspace_image_dir(root, "a/b").unwrap(),
            PathBuf::from("C:/ws/a/b")
        );
        assert!(workspace_image_dir(root, "../outside").is_err());
        assert!(workspace_image_dir(root, "a/../../b").is_err());
        assert!(workspace_image_dir(root, "C:/Windows").is_err());
        assert!(workspace_image_dir(root, "/etc").is_err());
    }

    #[test]
    fn save_writes_bytes_and_leaves_no_staging_file() {
        let root = temp_dir("save");
        let id = "sha256:deadbeef00112233445566778899aabbccddeeff00112233445566778899aabb";
        let path = save_image_to_workspace(&root, "dsh-image-gen", id, "image/png", b"bytes")
            .expect("写入应成功");
        assert!(path.starts_with(std::fs::canonicalize(&root).unwrap()));
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes");
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不许留下临时文件");
        cleanup(&root);
    }

    #[test]
    fn save_is_idempotent_for_same_attachment() {
        let root = temp_dir("idempotent");
        let id = "sha256:00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let first =
            save_image_to_workspace(&root, "", id, "image/png", b"one").expect("第一次应成功");
        // 同一份资产再保存一次：覆盖同名文件，不产生 image-xxx(1).png（TS :28-29 的语义）。
        let second =
            save_image_to_workspace(&root, "", id, "image/png", b"two").expect("第二次应成功");
        assert_eq!(first, second);
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        let count = std::fs::read_dir(&root).unwrap().count();
        assert_eq!(count, 1, "只应有一个文件");
        cleanup(&root);
    }

    #[test]
    fn existing_symlinked_folder_escape_is_rejected() {
        let base = temp_dir("symlink");
        let root = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&outside, root.join("link"));
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, root.join("link"));

        // 没有建符号链接的权限（Windows 未开发者模式）就跳过：这条断言本身已经
        // 用词法层测过，这里测的是真实路径层。
        if linked.is_err() {
            cleanup(&base);
            return;
        }

        let error = prepare_workspace_image_dir(&root, "link").expect_err("符号链接逃逸必须被拒绝");
        assert!(matches!(error, WorkspaceError::FolderEscape { .. }));
        cleanup(&base);
    }

    #[test]
    fn assert_allowed_accepts_child_and_rejects_outside() {
        let base = temp_dir("assert");
        let root = base.join("ws");
        let outside = base.join("outside");
        let child = root.join("dsh-image-gen");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let allowed = vec![root.clone()];

        let resolved = assert_workspace_allowed(&child, &allowed).expect("子目录应被允许");
        assert!(resolved.ends_with("dsh-image-gen"));
        assert!(matches!(
            assert_workspace_allowed(&outside, &allowed),
            Err(WorkspaceError::NotAllowed { .. })
        ));
        // 不存在的目录也拒绝（TS :232 realpath 直接 throw）。
        assert!(matches!(
            assert_workspace_allowed(&root.join("nope"), &allowed),
            Err(WorkspaceError::NotAllowed { .. })
        ));
        cleanup(&base);
    }

    #[test]
    fn delete_removes_generated_file_inside_root() {
        let root = temp_dir("delete");
        let target = root.join("image-0123abcd.png");
        std::fs::write(&target, b"x").unwrap();
        let roots = vec![root.clone()];
        assert!(delete_image_from_workspace(&target, &roots).unwrap());
        assert!(!target.exists());
        // 再删一次：目标已不在，按 TS :277 返回 true 而不是报错。
        assert!(delete_image_from_workspace(&target, &roots).unwrap());
        cleanup(&root);
    }

    #[test]
    fn delete_refuses_user_file_and_outside_root() {
        let base = temp_dir("delete-guard");
        let root = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let roots = vec![root.clone()];

        let user_file = root.join("photo.jpg");
        std::fs::write(&user_file, b"x").unwrap();
        assert!(!delete_image_from_workspace(&user_file, &roots).unwrap());
        assert!(user_file.exists(), "用户文件必须原样保留");

        let escaped = outside.join("image-0123abcd.png");
        std::fs::write(&escaped, b"x").unwrap();
        assert!(!delete_image_from_workspace(&escaped, &roots).unwrap());
        assert!(escaped.exists(), "根外的文件不许删");
        cleanup(&base);
    }

    #[test]
    fn delete_refuses_symlink_leaf() {
        let base = temp_dir("delete-link");
        let root = base.join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let secret = base.join("secret.txt");
        std::fs::write(&secret, b"secret").unwrap();
        let link = root.join("image-0123abcd.png");

        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&secret, &link);
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&secret, &link);
        if created.is_err() {
            cleanup(&base);
            return;
        }

        let roots = vec![root.clone()];
        assert!(!delete_image_from_workspace(&link, &roots).unwrap());
        assert!(secret.exists(), "链接目标必须原样保留");
        cleanup(&base);
    }

    #[test]
    fn delete_by_attachment_id_scans_legacy_folders() {
        let root = temp_dir("delete-by-id");
        let dir = root.join("images");
        std::fs::create_dir_all(&dir).unwrap();
        let id = "sha256:feedface00112233445566778899aabbccddeeff00112233445566778899aabb";
        let target = dir.join("image-feedface.webp");
        std::fs::write(&target, b"x").unwrap();

        assert!(delete_image_by_attachment_id(id, Some(&root), "", &[]).unwrap());
        assert!(!target.exists());
        // id 格式不对时不去扫盘（TS :336-339）。
        assert!(!delete_image_by_attachment_id("abc", Some(&root), "", &[]).unwrap());
        cleanup(&root);
    }

    #[test]
    fn parse_workspace_records_keeps_dsh_order() {
        let json = r#"{
          "global": { "workspaceIds": ["w-b", "w-a"] },
          "tables": { "workspaces": {
            "w-a": { "path": "D:\\B", "title": "  ", "sessionIds": ["s1", 2, "s2"] },
            "w-b": { "path": " D:\\A ", "title": "Alpha" },
            "w-c": { "path": "   " },
            "w-d": { "title": "没有 path" }
          } }
        }"#;
        let records = parse_workspace_records(json);
        // 顺序按 global.workspaceIds，而不是对象键的字典序 —— 否则「第一个工作区」会漂。
        assert_eq!(
            records.iter().map(|r| r.workspace_id.as_str()).collect::<Vec<_>>(),
            vec!["w-b", "w-a"]
        );
        assert_eq!(records[0].path, PathBuf::from("D:\\A"));
        assert_eq!(records[0].title, "Alpha");
        // 标题空白时用目录名兜底（TS :204-206）。
        assert_eq!(records[1].title, "B");
        // 非字符串 sessionIds 被过滤。
        assert_eq!(records[1].session_ids, vec!["s1", "s2"]);
        // 空路径 / 缺路径的记录整条丢弃。
        assert!(!records.iter().any(|r| r.workspace_id == "w-c"));
        assert!(!records.iter().any(|r| r.workspace_id == "w-d"));
    }

    #[test]
    fn broken_workspace_json_yields_no_roots() {
        assert!(parse_workspace_records("not json").is_empty());
        assert!(parse_workspace_records("{}").is_empty());
        assert!(parse_workspace_records(r#"{"tables":{"workspaces":[]}}"#).is_empty());
        assert!(read_workspace_records(Path::new("C:/definitely/missing/workspace.json")).is_empty());
    }

    #[test]
    fn root_set_dedupes_and_picks_first_as_default() {
        let mut roots = WorkspaceRoots::new();
        assert!(roots.remember("C:/ws"));
        assert!(!roots.remember("C:/ws/"));
        assert!(roots.remember("D:/other"));
        assert_eq!(roots.as_slice().len(), 2);
        assert_eq!(roots.default_root(), PathBuf::from("C:/ws"));
        // 发现的根排在已知根之后；两者都在允许集合里，并且 cwd 总在最后。
        let allowed = roots.allowed_roots(&[PathBuf::from("E:/discovered")]);
        assert_eq!(allowed[0], PathBuf::from("C:/ws"));
        assert!(allowed.contains(&PathBuf::from("E:/discovered")));
        assert_eq!(roots.default_root_with(&[PathBuf::from("E:/discovered")]), PathBuf::from("C:/ws"));

        let empty = WorkspaceRoots::new();
        assert_eq!(
            empty.default_root_with(&[PathBuf::from("E:/discovered")]),
            PathBuf::from("E:/discovered")
        );
    }

    #[test]
    fn save_file_streams_mp4_and_webm_atomically_without_tmp_leftovers() {
        let root = temp_dir("save-video");
        let source_dir = temp_dir("save-video-src");
        let id = "sha256:cafebabe00112233445566778899aabbccddeeff00112233445566778899aabb";

        assert_eq!(
            workspace_asset_name(id, "video/mp4").as_deref(),
            Some("video-cafebabe.mp4")
        );
        assert_eq!(
            workspace_asset_name(id, "video/webm").as_deref(),
            Some("video-cafebabe.webm")
        );

        for (ext, mime, payload) in [
            ("mp4", "video/mp4", b"streamed-mp4-content".as_slice()),
            ("webm", "video/webm", b"streamed-webm-content".as_slice()),
        ] {
            let src = source_dir.join(format!("src.{ext}"));
            std::fs::write(&src, payload).unwrap();
            let saved = save_file_to_workspace(&root, "dsh-image-gen", id, mime, &src)
                .expect("视频流式保存应成功");
            assert!(saved.starts_with(std::fs::canonicalize(&root).unwrap()));
            assert!(
                saved
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == format!("video-cafebabe.{ext}"))
            );
            assert_eq!(std::fs::read(&saved).unwrap(), payload);

            let leftovers: Vec<_> = std::fs::read_dir(saved.parent().unwrap())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "不许留下临时文件");
        }

        // 目录逃逸仍被拒绝
        let src = source_dir.join("src.mp4");
        assert!(matches!(
            save_file_to_workspace(&root, "../escape", id, "video/mp4", &src),
            Err(WorkspaceError::FolderEscape { .. })
        ));

        cleanup(&root);
        cleanup(&source_dir);
    }
}
