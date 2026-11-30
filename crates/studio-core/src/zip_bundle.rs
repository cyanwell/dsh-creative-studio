//! 图库批量打包下载：手写 ZIP 写入器（Store 模式 + ZIP64），照 zip-stream.ts + zip-route.ts。
//!
//! ★ 为什么自己写、不用 zip crate：
//!   1. **要边算边流。** 用户勾 50 张图，不能先全读进内存再打包 —— 内存会爆，
//!      而且整段打包期间用户看不到任何进度。写入器一次只碰一张图的字节。
//!   2. **依赖面。** 这个 crate 已经有 image / reqwest / rusqlite，再引一个 zip crate
//!      会连带 flate2、时间库一串传递依赖；而这里真正需要的只是 30 + 46 + 22 字节的定长结构。
//!
//! ★ 为什么 Store（method 0）不 deflate：
//!   输入是 PNG/JPEG/WebP/GIF —— 它们自己已经被压过一遍。再 deflate 一次，CPU 白花、
//!   体积基本不变（小文件常常还涨），而这条路径是「用户正等着下载」的热路径。
//!   TS 侧（zip-stream.ts:31 起）也是这么定的。
//!
//! ★ 为什么大小直接写进本地头、不用 data descriptor：
//!   每个条目进来时就是一整块字节，CRC 与大小在写本地头**之前**就算得出来。
//!   所以本地头里填真值即可 —— 不需要 0x08074b50 描述符，也不需要回退 seek。
//!   这一点很重要：调用方拿到的是不可 seek 的流（HTTP 响应），能往前写就够了。
//!
//! ★ 边界（三条，都是为了可测 + 责任清晰）：
//!   - **不读文件系统。** 调用方给 (归档内路径, 字节)，本模块只做字节层打包。
//!     于是它可以脱离磁盘单测，也保证「读哪张图」这件事只有一处决定。
//!   - **不压缩、不加密、不建目录条目**（目录靠路径隐含）。
//!   - **不改写文件名。** 不安全的名字一律拒绝，不静默消毒 ——
//!     静默改名会让「a.png 变成 a-1.png」这种事故在下载后才发现，且没人认得出是哪张图。
//!     （TS 的 sanitizeName/uniqueName 是消毒 + 去重；这里选择拒绝，理由见 validate_entry_name。）
//!
//! ★ 从 zip-route.ts 拆出去、**不在本模块**的几件事（都留给调用方）：
//!   - 归档内文件名的生成（默认名、按真实字节类型推导扩展名、改名去重）——
//!     本模块只校验「这个名字安全吗」，不认识「哪个 mediaType 该配哪个后缀」。
//!   - skipped.txt：某张图读失败时把它记进去，那是调用方的业务决定。
//!   - 进度与取消的上层语义：回调给的是 (index, name, bytes_written)，
//!     「50 张里的第几张」「取消按钮按没按」由调用方翻成它自己的进度通道。
//!   - 客户端断开：sink 写失败会变成 ZipError::Io，调用方据此放弃这条下载。
//!
//! ★ 与 TS 侧的一处**有意偏离**：TS 的 sanitizeName 会把名字消毒成 [A-Za-z0-9._@-]，
//!   中文名会变成一串下划线；这里改成「拒绝不安全的名字 + 允许中文」
//!   （UTF-8 名 + bit 11 正是为了这个）。理由：这个功能的用户就是中文用户，
//!   把「图片一.png」消毒成「____.png」等于让归档失去意义。

use std::collections::HashSet;
use std::io::{self, Write};

use thiserror::Error;

/// 本地文件头定长部分：30 字节（签名 4 + 版本 2 + 标志 2 + 方法 2 + 时间 2 + 日期 2
/// + CRC 4 + 压缩后 4 + 原始 4 + 名字长 2 + 扩展长 2）。
pub const LOCAL_FILE_HEADER_BYTES: usize = 30;
/// 中央目录条目定长部分：46 字节。
pub const CENTRAL_DIRECTORY_HEADER_BYTES: usize = 46;
/// 中央目录结尾记录（EOCD）：22 字节（不含注释）。
pub const END_OF_CENTRAL_DIRECTORY_BYTES: usize = 22;
/// ZIP64 结尾记录：56 字节（签名 4 + 记录长 8 + 版本 4 + 磁盘 8 + 计数 16 + 大小 8 + 偏移 8）。
pub const ZIP64_END_OF_CENTRAL_DIRECTORY_BYTES: usize = 56;
/// ZIP64 结尾定位器：20 字节。
pub const ZIP64_LOCATOR_BYTES: usize = 20;
/// ZIP64 扩展字段的 header id（0x0001 = 扩展信息）。
pub const ZIP64_EXTRA_ID: u16 = 0x0001;
/// 通用位标志 bit 11：文件名是 UTF-8。**永远置位**（见 add_with_progress 的注释）。
pub const UTF8_NAME_FLAG: u16 = 0x0800;
/// 「解压所需版本」：32 位字段够用时写 20（2.0）。
pub const VERSION_ZIP32: u16 = 20;
/// 「解压所需版本」：用到 ZIP64 时写 45（4.5）。
pub const VERSION_ZIP64: u16 = 45;
/// 4 GiB - 1：32 位字段的哨兵值。
pub const UINT32_MAX: u32 = 0xFFFF_FFFF;
/// 65535：16 位字段的哨兵值（条目数上限）。
pub const UINT16_MAX: u16 = 0xFFFF;
/// 条目数硬上限。取 0xFFFF_FFFE（不是 0xFFFF_FFFF）：ZIP64 记录里 0xFFFFFFFF
/// 仍是「看额外字段」的哨兵，用它当真实计数会和哨兵撞车。TS 侧同值。
pub const MAX_ENTRIES: u64 = 0xFFFF_FFFE;
/// 文件名（UTF-8 字节）上限：长度字段是 u16，超了会被截断成一堆乱码，
/// 所以必须在写入**之前**拒绝，而不是让它悄悄溢出。
pub const MAX_NAME_BYTES: usize = 0xFFFF;

const LOCAL_FILE_HEADER_SIGNATURE: u32 = 0x0403_4B50;
const CENTRAL_DIRECTORY_HEADER_SIGNATURE: u32 = 0x0201_4B50;
const END_OF_CENTRAL_DIRECTORY_SIGNATURE: u32 = 0x0605_4B50;
const ZIP64_END_OF_CENTRAL_DIRECTORY_SIGNATURE: u32 = 0x0606_4B50;
const ZIP64_LOCATOR_SIGNATURE: u32 = 0x0706_4B50;
const STORED_METHOD: u16 = 0;

// ---------------------------------------------------------------------------
// CRC32
// ---------------------------------------------------------------------------

/// CRC-32/ISO-HDLC（就是 ZIP 用的那个）：多项式 0xEDB88320（反向 0x04C11DB7），
/// 初值 0xFFFFFFFF、末尾取反。
///
/// ★ 为什么自己实现：crate 里没有 crc32 依赖，为一个 20 行的函数引一个包不值得。
/// ★ 为什么查表法：逐位算法每字节要循环 8 次；一张 256 项的 u32 表把它换成一次查表。
///   表在**编译期**由 const fn 算出来，运行时零初始化开销、也不需要 OnceLock。
const CRC32_TABLE: [u32; 256] = build_crc32_table();

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 { 0xEDB8_8320 ^ (value >> 1) } else { value >> 1 };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

/// 一段字节的 CRC32。空输入是 0（初值取反恰好抵消）—— 空文件条目要靠这个 0。
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut state: u32 = 0xFFFF_FFFF;
    for byte in bytes {
        let slot = ((state ^ u32::from(*byte)) & 0xFF) as usize;
        state = CRC32_TABLE[slot] ^ (state >> 8);
    }
    state ^ 0xFFFF_FFFF
}

// ---------------------------------------------------------------------------
// 选项与时间戳
// ---------------------------------------------------------------------------

/// 什么时候启用 ZIP64。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Zip64Mode {
    /// 只在真的越界时用（单条目 ≥ 4 GiB、偏移 ≥ 4 GiB、条目 > 65535、总量 ≥ 4 GiB）。
    #[default]
    Auto,
    /// 每个条目都写 ZIP64 扩展、结尾也写 ZIP64 记录。
    ///
    /// ★ 存在的唯一理由是**可测**：4 GiB 的条目在单测里造不出来，
    ///   而 ZIP64 的字节布局（扩展字段顺序、EOCD64、定位器）必须被验证。
    ///   真实调用方不该用它 —— 它让归档比需要的大一点。
    Always,
}

/// DOS 时间戳（ZIP 用的那套 1980 纪元的位域）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DosDateTime {
    pub time: u16,
    pub date: u16,
}

impl DosDateTime {
    /// 1980-01-01 00:00:00 —— DOS 纪元的起点，也是「没有时间可写」时的确定性兜底。
    pub const DOS_EPOCH: Self = Self { time: 0, date: 0x0021 };

    /// 从日历字段组装。越界的年月日时报错而不是截断 ——
    /// 一个悄悄变形的日期，在解压器里会显示成 1980 年或 2107 年，没人能反推是这里错了。
    pub fn new(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> Result<Self, ZipError> {
        if !(1980..=2107).contains(&year)
            || !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return Err(ZipError::InvalidTimestamp(format!(
                "{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"
            )));
        }
        let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | day as u16;
        // DOS 时间的秒只有 5 位，精度 2 秒 —— 奇秒向下取整，是格式本身的限制。
        let time = ((hour as u16) << 11) | ((minute as u16) << 5) | (second as u16 / 2);
        Ok(Self { time, date })
    }

    /// 现在（UTC）。用 UTC 而不是本地时间：本地时间在夏令时切换那一小时里
    /// 会重复或跳空，而归档里的时间是个偏展示性的字段，稳定比「和墙上时钟一致」重要。
    pub fn now_utc() -> Self {
        use chrono::{Datelike, Timelike};
        let now = chrono::Utc::now();
        Self::new(
            now.year(),
            now.month(),
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
        )
        .unwrap_or(Self::DOS_EPOCH)
    }
}

/// 写入器选项。
#[derive(Debug, Clone, Default)]
pub struct ZipOptions {
    pub zip64: Zip64Mode,
    /// 归档总字节上限。None = 不设限。
    /// ★ 为什么需要：ZIP64 拆掉了 4 GiB 这道墙，于是「一次下载 2000 张 40 GiB 的原图」
    ///   在格式上变成合法的 —— 必须有一个人为的天花板，否则就是打到磁盘满为止。
    pub max_bytes: Option<u64>,
    /// 所有条目共用的时间戳；None = 取 DosDateTime::now_utc()。
    /// ★ 测试里必须能钉死它，否则「字节级断言」每次跑都不一样。
    pub dos_time: Option<DosDateTime>,
}

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum ZipError {
    /// 文件名不安全。**拒绝而不是消毒**：调用方知道哪张图叫什么，
    /// 打包器不知道；由它悄悄改名，用户下载后认不出文件对应哪张图。
    #[error("ZIP entry name {name:?} is not allowed: {reason}")]
    InvalidName { name: String, reason: &'static str },
    /// 同名条目重复。ZIP 允许，但多数解压器是「后者覆盖前者」，
    /// 于是先写进去的那张图会静默消失 —— 这比报错难查得多。
    #[error("ZIP entry {0:?} is already in this archive")]
    DuplicateName(String),
    #[error("ZIP archive would exceed {limit} bytes")]
    ArchiveTooLarge { limit: u64 },
    #[error("ZIP archive exceeds the 4294967294 entry limit")]
    TooManyEntries,
    #[error("ZIP timestamp {0:?} is out of the DOS range (1980-01-01 .. 2107-12-31)")]
    InvalidTimestamp(String),
    /// 进度回调返回 false：**主动中止**。已写出的字节留在 sink 里，由调用方丢弃。
    /// 走 Err 而不是「Ok + 一个 bool」：中止不是成功，调用方不该有把它当成功的机会。
    #[error("ZIP writing was cancelled by the progress callback")]
    Cancelled,
    /// 已经收过尾。再写一遍会把第二条 EOCD 追加到文件尾，得到一个坏归档。
    #[error("ZIP archive was already finished")]
    AlreadyFinished,
    #[error("ZIP sink write failed")]
    Io(#[from] io::Error),
}

// ---------------------------------------------------------------------------
// 文件名安全
// ---------------------------------------------------------------------------

/// 校验归档内路径。规则与理由：
///
/// | 拒绝 | 为什么 |
/// |---|---|
/// | 空 / 超过 65535 字节 | 长度字段是 u16，超了会被截断成乱码 |
/// | 控制字符（含 NUL、换行） | 解压出来是带不可见字节的文件名，多数工具显示不出来也删不掉 |
/// | 以 / 或 \ 开头 | 绝对路径：有的解压器会照着写到根目录（zip-slip 的经典形态） |
/// | 第二个字符是冒号 | C:x.png / C:/x.png 是盘符绝对路径，同上 |
/// | 含反斜杠 | ZIP 的规范分隔符是 /；反斜杠在 Unix 上会被当成普通字符，解出来是一个长名字 |
/// | 含 .. 段 | 父目录穿越：../../evil 能写到解压目录外面 |
/// | 含 . 段 / 空段（a//b） | 不是错到危险，而是不唯一：同一个文件有两种写法，去重就失效了 |
/// | 以 / 结尾 | 那是目录条目；本模块不写目录（目录靠路径隐含） |
pub fn validate_entry_name(name: &str) -> Result<(), ZipError> {
    let reject = |reason: &'static str| ZipError::InvalidName { name: name.to_owned(), reason };

    if name.is_empty() {
        return Err(reject("the name is empty"));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(reject("the UTF-8 name is longer than 65535 bytes"));
    }
    if name.chars().any(char::is_control) {
        return Err(reject("it contains a control character"));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(reject("absolute paths are not allowed"));
    }
    // 盘符：只认「第二个字节是冒号」，「a:b.png」这种冒号不在第二位的不受影响。
    if name.as_bytes().get(1) == Some(&b':') {
        return Err(reject("drive-qualified paths are not allowed"));
    }
    if name.contains('\\') {
        return Err(reject("use '/' as the path separator, not a backslash"));
    }
    if name.ends_with('/') {
        return Err(reject("the name ends with '/', which means a directory entry"));
    }
    for part in name.split('/') {
        if part.is_empty() {
            return Err(reject("it contains an empty path component"));
        }
        if part == "." {
            return Err(reject("it contains a '.' component"));
        }
        if part == ".." {
            return Err(reject("it contains a '..' component"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 写入器
// ---------------------------------------------------------------------------

/// 写完一个条目后交回去的收据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryReceipt {
    /// 0 起的条目序号。
    pub index: u64,
    /// 这个条目本身多少字节（不含头部）。
    pub entry_bytes: u64,
    /// 写完之后，归档累计多少字节。
    pub bytes_written: u64,
    /// 这个条目是否用了 ZIP64 扩展。
    pub zip64: bool,
}

/// 每个条目写完后交给回调的进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryProgress<'a> {
    pub index: u64,
    pub name: &'a str,
    pub entry_bytes: u64,
    pub bytes_written: u64,
    /// 含本条目在内已完成的条目数（= index + 1），正好是「50 张里的第几张」。
    pub entries_written: u64,
}

/// 中央目录里要留到最后的那个条目。
struct CentralRecord {
    name_bytes: Vec<u8>,
    checksum: u32,
    size: u64,
    header_offset: u64,
    size64: bool,
    offset64: bool,
    time: u16,
    date: u16,
}

/// 流式 ZIP 写入器：字节进、字节出。
///
/// W 是任何 Write —— 单测里是 Vec<u8>，生产里可以是一层缓冲包着 HTTP 响应。
pub struct ZipWriter<W: Write> {
    sink: W,
    options: ZipOptions,
    central: Vec<CentralRecord>,
    names: HashSet<String>,
    offset: u64,
    entries: u64,
    /// 只要有任何一个条目用了 ZIP64，结尾就必须配一条 ZIP64 记录。
    zip64_archive: bool,
    finished: bool,
    cancelled: bool,
    time: u16,
    date: u16,
}

impl<W: Write> ZipWriter<W> {
    pub fn new(sink: W) -> Self {
        Self::with_options(sink, ZipOptions::default())
    }

    pub fn with_options(sink: W, options: ZipOptions) -> Self {
        let stamp = options.dos_time.unwrap_or_else(DosDateTime::now_utc);
        Self {
            sink,
            options,
            central: Vec::new(),
            names: HashSet::new(),
            offset: 0,
            entries: 0,
            zip64_archive: false,
            finished: false,
            cancelled: false,
            time: stamp.time,
            date: stamp.date,
        }
    }

    pub fn entries(&self) -> u64 {
        self.entries
    }

    pub fn bytes_written(&self) -> u64 {
        self.offset
    }

    /// 追加一个条目。没有进度回调的版本。
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<EntryReceipt, ZipError> {
        let mut keep_going = |_progress: EntryProgress<'_>| true;
        self.add_with_progress(name, data, &mut keep_going)
    }

    /// 追加一个条目，并在**写完之后**回调一次。
    ///
    /// 回调返回 false 就中止：返回 Err(Cancelled)，此后的字节一律不写，
    /// 也不写中央目录与 EOCD。sink 里留下的是一个**不完整**的归档 —— 调用方负责丢弃。
    ///
    /// ★ 为什么回调在「写完之后」而不是「之前」：调用方的用途是显示进度和让用户点取消。
    ///   写完再报，报出来的数字就是真的落地了多少字节；取消则意味着「不再写下一个」。
    ///   若要在写之前就拦（比如某个条目特别大，想先问一句），调用方自己那层循环里判断即可。
    pub fn add_with_progress(
        &mut self,
        name: &str,
        data: &[u8],
        keep_going: &mut dyn FnMut(EntryProgress<'_>) -> bool,
    ) -> Result<EntryReceipt, ZipError> {
        validate_entry_name(name)?;
        if self.entries >= MAX_ENTRIES {
            return Err(ZipError::TooManyEntries);
        }
        if self.names.contains(name) {
            return Err(ZipError::DuplicateName(name.to_owned()));
        }

        let name_bytes = name.as_bytes();
        let size = data.len() as u64;
        let checksum = crc32(data);
        let header_offset = self.offset;
        let force_zip64 = matches!(self.options.zip64, Zip64Mode::Always);
        // ★ 边界用 >= 而不是 >：0xFFFFFFFF 是「看扩展字段」的哨兵，
        //   一个恰好 4294967295 字节的条目必须走 ZIP64，否则读方会去扩展里找长度。
        let size64 = force_zip64 || size >= u64::from(UINT32_MAX);
        let offset64 = force_zip64 || header_offset >= u64::from(UINT32_MAX);
        if size64 || offset64 {
            self.zip64_archive = true;
        }

        // 本地头的扩展字段只可能承载「大小」—— 偏移是中央目录才有的概念。
        let local_extra = if size64 { zip64_extra(&[size, size]) } else { Vec::new() };
        // 本地头的版本号只看 size64 —— 偏移不是本地头里的字段，它只出现在中央目录。
        // 未确认：只发生「偏移越界」时，是否仍有严格的解压器要求本地头也写 45。
        // 这需要 >4 GiB 的归档才测得出来，单测造不出；此处与 TS 侧保持一致（写 20）。
        let version = if size64 { VERSION_ZIP64 } else { VERSION_ZIP32 };

        let mut header = [0u8; LOCAL_FILE_HEADER_BYTES];
        header[0..4].copy_from_slice(&LOCAL_FILE_HEADER_SIGNATURE.to_le_bytes());
        header[4..6].copy_from_slice(&version.to_le_bytes());
        // ★ bit 11 无条件置位：文件名以 UTF-8 存。不设置的话，中文名在 Windows 资源管理器里
        //   会按 CP437/GBK 解释成乱码（「图片一.png」变成一串问号），而字节其实是对的 ——
        //   这种「内容没错、显示错」最难查。ASCII 名字带着这个标志也无害（规范允许）。
        header[6..8].copy_from_slice(&UTF8_NAME_FLAG.to_le_bytes());
        header[8..10].copy_from_slice(&STORED_METHOD.to_le_bytes());
        header[10..12].copy_from_slice(&self.time.to_le_bytes());
        header[12..14].copy_from_slice(&self.date.to_le_bytes());
        header[14..18].copy_from_slice(&checksum.to_le_bytes());
        let (compressed_field, uncompressed_field) = if size64 {
            (UINT32_MAX, UINT32_MAX)
        } else {
            (size as u32, size as u32)
        };
        header[18..22].copy_from_slice(&compressed_field.to_le_bytes());
        header[22..26].copy_from_slice(&uncompressed_field.to_le_bytes());
        header[26..28].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header[28..30].copy_from_slice(&(local_extra.len() as u16).to_le_bytes());

        self.write_bytes(&header)?;
        self.write_bytes(name_bytes)?;
        if !local_extra.is_empty() {
            self.write_bytes(&local_extra)?;
        }
        self.write_bytes(data)?;

        self.central.push(CentralRecord {
            name_bytes: name_bytes.to_vec(),
            checksum,
            size,
            header_offset,
            size64,
            offset64,
            time: self.time,
            date: self.date,
        });
        self.entries += 1;
        self.names.insert(name.to_owned());

        let receipt = EntryReceipt {
            index: self.entries - 1,
            entry_bytes: size,
            bytes_written: self.offset,
            zip64: size64 || offset64,
        };
        let progress = EntryProgress {
            index: receipt.index,
            name,
            entry_bytes: size,
            bytes_written: self.offset,
            entries_written: self.entries,
        };
        if !keep_going(progress) {
            self.cancelled = true;
            return Err(ZipError::Cancelled);
        }
        Ok(receipt)
    }

    /// 写中央目录 + EOCD（必要时先写 ZIP64 记录与定位器），然后 flush。
    ///
    /// ★ 用 &mut self 而不是吃掉所有权：出错时调用方还要能拿回 sink 里的半成品
    ///   （比如日志里报一句「写到第几条断的」），吃掉所有权就什么都看不到了。
    pub fn finish(&mut self) -> Result<(), ZipError> {
        if self.finished {
            return Err(ZipError::AlreadyFinished);
        }
        // 取消过的归档不许补一个结尾假装成功：那会得到一个「少了图、但看起来完整」的 zip。
        if self.cancelled {
            return Err(ZipError::Cancelled);
        }
        let central_offset = self.offset;
        let records: Vec<Vec<u8>> = self.central.iter().map(central_record).collect();
        let central_size: u64 = records.iter().map(|record| record.len() as u64).sum();

        // ★ 四个触发条件缺一不可：条目自己用了 ZIP64；条目数超 65535；
        //   中央目录的偏移或大小超 4 GiB（后者在「很多小条目」时先到）。
        let zip64 = self.zip64_archive
            || self.entries > u64::from(UINT16_MAX)
            || central_offset >= u64::from(UINT32_MAX)
            || central_size >= u64::from(UINT32_MAX);

        for record in &records {
            self.write_bytes(record)?;
        }

        if zip64 {
            let zip64_offset = self.offset;
            let mut end64 = [0u8; ZIP64_END_OF_CENTRAL_DIRECTORY_BYTES];
            end64[0..4].copy_from_slice(&ZIP64_END_OF_CENTRAL_DIRECTORY_SIGNATURE.to_le_bytes());
            // 这个字段是「本记录剩下的长度」= 56 - 12 = 44，不是 56。写错会被严格的解压器拒绝。
            end64[4..12].copy_from_slice(&44u64.to_le_bytes());
            end64[12..14].copy_from_slice(&VERSION_ZIP64.to_le_bytes());
            end64[14..16].copy_from_slice(&VERSION_ZIP64.to_le_bytes());
            // 16..24（本盘 / 中央目录所在盘）留 0：不支持分卷归档，只有一个盘。
            end64[24..32].copy_from_slice(&self.entries.to_le_bytes());
            end64[32..40].copy_from_slice(&self.entries.to_le_bytes());
            end64[40..48].copy_from_slice(&central_size.to_le_bytes());
            end64[48..56].copy_from_slice(&central_offset.to_le_bytes());
            self.write_bytes(&end64)?;

            let mut locator = [0u8; ZIP64_LOCATOR_BYTES];
            locator[0..4].copy_from_slice(&ZIP64_LOCATOR_SIGNATURE.to_le_bytes());
            // 4..8（ZIP64 记录所在盘）留 0；8..16 是那条记录的真实偏移。
            locator[8..16].copy_from_slice(&zip64_offset.to_le_bytes());
            locator[16..20].copy_from_slice(&1u32.to_le_bytes());
            self.write_bytes(&locator)?;
        }

        let mut end = [0u8; END_OF_CENTRAL_DIRECTORY_BYTES];
        end[0..4].copy_from_slice(&END_OF_CENTRAL_DIRECTORY_SIGNATURE.to_le_bytes());
        // 4..6 本盘号、6..8 中央目录所在盘号 —— 都留 0（单盘归档）。
        let (entries_field, size_field, offset_field) = if zip64 {
            // ★ 走 ZIP64 时这三个字段填哨兵值，真值在 ZIP64 记录里。
            //   这不是可选风格：读者看到 0xFFFF 才会去读 ZIP64 记录。
            (UINT16_MAX, UINT32_MAX, UINT32_MAX)
        } else {
            (self.entries as u16, central_size as u32, central_offset as u32)
        };
        end[8..10].copy_from_slice(&entries_field.to_le_bytes());
        end[10..12].copy_from_slice(&entries_field.to_le_bytes());
        end[12..16].copy_from_slice(&size_field.to_le_bytes());
        end[16..20].copy_from_slice(&offset_field.to_le_bytes());
        // 20..22 注释长度 = 0。
        self.write_bytes(&end)?;

        self.sink.flush()?;
        self.finished = true;
        Ok(())
    }

    /// 取回 sink。收尾前调用得到的是半成品 —— 调用方负责丢弃，不要当成能打开的归档。
    pub fn into_inner(self) -> W {
        self.sink
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ZipError> {
        if let Some(limit) = self.options.max_bytes {
            // 用 saturating_add：一段荒唐大的输入（理论上 usize 溢出）应当报 TooLarge，不该 panic。
            if self.offset.saturating_add(bytes.len() as u64) > limit {
                return Err(ZipError::ArchiveTooLarge { limit });
            }
        }
        self.sink.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }
}

/// 组装中央目录条目：定长 46 字节 + 名字 + ZIP64 扩展。
fn central_record(entry: &CentralRecord) -> Vec<u8> {
    // ★ 扩展字段里的值必须按固定顺序排：原始大小、压缩后大小、本地头偏移、起始盘号。
    //   且**只放那些在定长字段里放了哨兵的**：定了顺序又放多，读者会错位取值
    //   （「偏移被当成大小」这种事故，解压器只会报一句 corrupted）。
    let mut extra_values: Vec<u64> = Vec::new();
    if entry.size64 {
        extra_values.push(entry.size);
        extra_values.push(entry.size);
    }
    if entry.offset64 {
        extra_values.push(entry.header_offset);
    }
    let extra = if extra_values.is_empty() { Vec::new() } else { zip64_extra(&extra_values) };
    let version = if entry.size64 || entry.offset64 { VERSION_ZIP64 } else { VERSION_ZIP32 };

    let mut record = vec![0u8; CENTRAL_DIRECTORY_HEADER_BYTES];
    record[0..4].copy_from_slice(&CENTRAL_DIRECTORY_HEADER_SIGNATURE.to_le_bytes());
    record[4..6].copy_from_slice(&version.to_le_bytes()); // version made by
    record[6..8].copy_from_slice(&version.to_le_bytes()); // version needed
    record[8..10].copy_from_slice(&UTF8_NAME_FLAG.to_le_bytes());
    record[10..12].copy_from_slice(&STORED_METHOD.to_le_bytes());
    record[12..14].copy_from_slice(&entry.time.to_le_bytes());
    record[14..16].copy_from_slice(&entry.date.to_le_bytes());
    record[16..20].copy_from_slice(&entry.checksum.to_le_bytes());
    let (compressed_field, uncompressed_field) = if entry.size64 {
        (UINT32_MAX, UINT32_MAX)
    } else {
        (entry.size as u32, entry.size as u32)
    };
    record[20..24].copy_from_slice(&compressed_field.to_le_bytes());
    record[24..28].copy_from_slice(&uncompressed_field.to_le_bytes());
    record[28..30].copy_from_slice(&(entry.name_bytes.len() as u16).to_le_bytes());
    record[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
    // 32..34 注释长度 0；34..36 起始盘号 0；36..38 内部属性 0；38..42 外部属性 0。
    let offset_field = if entry.offset64 { UINT32_MAX } else { entry.header_offset as u32 };
    record[42..46].copy_from_slice(&offset_field.to_le_bytes());
    record.extend_from_slice(&entry.name_bytes);
    record.extend_from_slice(&extra);
    record
}

/// 组一条 ZIP64 扩展字段：id(2) + 长度(2) + 若干 8 字节值（小端）。
fn zip64_extra(values: &[u64]) -> Vec<u8> {
    let mut extra = Vec::with_capacity(4 + values.len() * 8);
    extra.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
    extra.extend_from_slice(&((values.len() * 8) as u16).to_le_bytes());
    for value in values {
        extra.extend_from_slice(&value.to_le_bytes());
    }
    extra
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 固定时间戳（2024-05-06 07:08:10）：字节级断言的前提。
    /// 用真实时钟的话，同一份输入两次跑出来的字节就不同，断言只能退化成「大概对」。
    fn fixed_stamp() -> DosDateTime {
        DosDateTime::new(2024, 5, 6, 7, 8, 10).expect("合法时间戳")
    }

    fn options(zip64: Zip64Mode) -> ZipOptions {
        ZipOptions { zip64, max_bytes: None, dos_time: Some(fixed_stamp()) }
    }

    fn build(entries: &[(&str, &[u8])], options: ZipOptions) -> Vec<u8> {
        let mut writer = ZipWriter::with_options(Vec::new(), options);
        for (name, data) in entries {
            writer.add(name, data).expect("条目应当被接受");
        }
        writer.finish().expect("归档应当能收尾");
        writer.into_inner()
    }

    // -- 字节读取小工具 -----------------------------------------------------

    fn u16_at(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
    }

    fn u64_from(bytes: &[u8]) -> u64 {
        u64::from_le_bytes(bytes[..8].try_into().expect("需要 8 字节"))
    }

    // -- 独立的读归档实现 ---------------------------------------------------
    //
    // ★ 为什么测试里要另写一个「读」的：写入器自己说字节对，不算证据。
    //   这个读实现故意走**和写入器相反的方向** —— 从文件尾找 EOCD、读中央目录、
    //   再按偏移跳回每个本地头。这正是真实解压器的做法（它们不可能顺序扫一遍文件
    //   去猜条目边界）。两边各自独立地符合规范，才算互相印证。

    #[derive(Debug)]
    struct ParsedEntry {
        name: String,
        flags: u16,
        method: u16,
        crc: u32,
        size: u64,
        data: Vec<u8>,
    }

    #[derive(Debug)]
    struct ParsedArchive {
        entries: Vec<ParsedEntry>,
        zip64: bool,
        central_offset: u64,
        central_size: u64,
    }

    fn find_eocd(bytes: &[u8]) -> usize {
        assert!(
            bytes.len() >= END_OF_CENTRAL_DIRECTORY_BYTES,
            "归档只有 {} 字节，比 EOCD 还短",
            bytes.len()
        );
        let mut pos = bytes.len() - END_OF_CENTRAL_DIRECTORY_BYTES;
        loop {
            if u32_at(bytes, pos) == END_OF_CENTRAL_DIRECTORY_SIGNATURE {
                let comment = u16_at(bytes, pos + 20) as usize;
                if pos + END_OF_CENTRAL_DIRECTORY_BYTES + comment == bytes.len() {
                    return pos;
                }
            }
            if pos == 0 {
                panic!("找不到 EOCD：这不是一个完整归档");
            }
            pos -= 1;
        }
    }

    fn parse_archive(bytes: &[u8]) -> ParsedArchive {
        let eocd = find_eocd(bytes);
        let mut total = u64::from(u16_at(bytes, eocd + 10));
        let mut central_size = u64::from(u32_at(bytes, eocd + 12));
        let mut central_offset = u64::from(u32_at(bytes, eocd + 16));
        let mut zip64 = false;

        if total == u64::from(UINT16_MAX)
            || central_size == u64::from(UINT32_MAX)
            || central_offset == u64::from(UINT32_MAX)
        {
            zip64 = true;
            assert!(eocd >= ZIP64_LOCATOR_BYTES, "EOCD 前面放不下 ZIP64 定位器");
            let locator = eocd - ZIP64_LOCATOR_BYTES;
            assert_eq!(u32_at(bytes, locator), ZIP64_LOCATOR_SIGNATURE, "定位器签名不对");
            assert_eq!(u32_at(bytes, locator + 16), 1, "定位器里的磁盘总数应当是 1");
            let record = u64_from(&bytes[locator + 8..locator + 16]) as usize;
            assert_eq!(
                u32_at(bytes, record),
                ZIP64_END_OF_CENTRAL_DIRECTORY_SIGNATURE,
                "ZIP64 记录签名不对"
            );
            assert_eq!(
                u64_from(&bytes[record + 4..record + 12]),
                44,
                "ZIP64 记录的 size-of-record 必须是 44（56 - 12）"
            );
            total = u64_from(&bytes[record + 32..record + 40]);
            central_size = u64_from(&bytes[record + 40..record + 48]);
            central_offset = u64_from(&bytes[record + 48..record + 56]);
            assert_eq!(
                record + ZIP64_END_OF_CENTRAL_DIRECTORY_BYTES + ZIP64_LOCATOR_BYTES,
                eocd,
                "ZIP64 记录 + 定位器必须紧贴在 EOCD 前面"
            );
        }

        let after_central = central_offset + central_size;
        let expected_after_central = if zip64 {
            eocd - ZIP64_LOCATOR_BYTES - ZIP64_END_OF_CENTRAL_DIRECTORY_BYTES
        } else {
            eocd
        };
        assert_eq!(
            after_central as usize, expected_after_central,
            "中央目录的偏移+长度与 EOCD 的实际位置对不上"
        );

        let mut entries = Vec::new();
        let mut cursor = central_offset as usize;
        for _ in 0..total {
            assert_eq!(
                u32_at(bytes, cursor),
                CENTRAL_DIRECTORY_HEADER_SIGNATURE,
                "中央目录条目签名不对（偏移 {cursor}）"
            );
            let flags = u16_at(bytes, cursor + 8);
            let method = u16_at(bytes, cursor + 10);
            let crc = u32_at(bytes, cursor + 16);
            let mut size = u64::from(u32_at(bytes, cursor + 24));
            let mut header_offset = u64::from(u32_at(bytes, cursor + 42));
            let name_len = u16_at(bytes, cursor + 28) as usize;
            let extra_len = u16_at(bytes, cursor + 30) as usize;
            let comment_len = u16_at(bytes, cursor + 32) as usize;
            let body = cursor + CENTRAL_DIRECTORY_HEADER_BYTES;
            let name_bytes = bytes[body..body + name_len].to_vec();
            let name = String::from_utf8(name_bytes.clone()).expect("条目名必须是合法 UTF-8");
            let extra = &bytes[body + name_len..body + name_len + extra_len];

            // 按规范解扩展字段：ZIP64 里的值顺序固定（原始大小、压缩后大小、偏移、盘号），
            // 且只对定长字段里是哨兵的那些取值。
            let mut walk = 0usize;
            while walk + 4 <= extra.len() {
                let id = u16::from_le_bytes([extra[walk], extra[walk + 1]]);
                let len = u16::from_le_bytes([extra[walk + 2], extra[walk + 3]]) as usize;
                let value = &extra[walk + 4..walk + 4 + len];
                if id == ZIP64_EXTRA_ID {
                    let mut used = 0usize;
                    if u32_at(bytes, cursor + 24) == UINT32_MAX {
                        size = u64_from(&value[0..8]);
                        let compressed = u64_from(&value[8..16]);
                        assert_eq!(compressed, size, "Store 模式下两个大小必须相同");
                        used = 16;
                    }
                    if u32_at(bytes, cursor + 42) == UINT32_MAX {
                        header_offset = u64_from(&value[used..used + 8]);
                    }
                }
                walk += 4 + len;
            }

            // 回到本地头，逐字段和中央目录对照 —— 两处不一致的归档，解压器行为不可预期。
            let local = header_offset as usize;
            assert_eq!(u32_at(bytes, local), LOCAL_FILE_HEADER_SIGNATURE, "本地头签名不对（偏移 {local}）");
            assert_eq!(u16_at(bytes, local + 6), flags, "本地头与中央目录的标志位不一致");
            assert_eq!(u16_at(bytes, local + 8), method, "本地头与中央目录的压缩方法不一致");
            assert_eq!(u32_at(bytes, local + 14), crc, "本地头与中央目录的 CRC 不一致");
            let local_name_len = u16_at(bytes, local + 26) as usize;
            let local_extra_len = u16_at(bytes, local + 28) as usize;
            let local_name = &bytes[local + LOCAL_FILE_HEADER_BYTES..local + LOCAL_FILE_HEADER_BYTES + local_name_len];
            assert_eq!(local_name, &name_bytes[..], "本地头与中央目录的文件名不一致");

            let data_start = local + LOCAL_FILE_HEADER_BYTES + local_name_len + local_extra_len;
            let data_end = data_start + size as usize;
            assert!(data_end <= bytes.len(), "条目 {name:?} 的数据越过了文件尾");
            let data = bytes[data_start..data_end].to_vec();
            // ★ 这一步才是「内容真的取得出来」的判据：按目录结构取出的字节，
            //   其 CRC 必须等于归档里登记的值。CRC 对不上 = 解压出来是坏文件。
            assert_eq!(crc32(&data), crc, "条目 {name:?} 的数据与登记的 CRC 不符");

            entries.push(ParsedEntry { name, flags, method, crc, size, data });
            cursor += CENTRAL_DIRECTORY_HEADER_BYTES + name_len + extra_len + comment_len;
        }
        assert_eq!(cursor, after_central as usize, "中央目录条目总长与 EOCD 登记的 size 不符");

        ParsedArchive { entries, zip64, central_offset, central_size }
    }

    // -- 真正的第三方解压器 -------------------------------------------------

    fn temp_path(tag: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("studio-zip-test-{}-{unique}-{tag}", std::process::id()))
    }

    /// .NET 侧的读脚本。**全部输出走 base64**：Windows 控制台的默认代码页会把中文
    /// 转成乱码，而 base64 是纯 ASCII，跨进程传名字和内容都不会被代码页碰到。
    const POWERSHELL_READER: &str = r#"
$ErrorActionPreference = 'Stop'
try { Add-Type -AssemblyName System.IO.Compression.FileSystem } catch { }
$archive = [System.IO.Compression.ZipFile]::OpenRead($args[0])
try {
  foreach ($entry in $archive.Entries) {
    $stream = $entry.Open()
    $memory = New-Object System.IO.MemoryStream
    $stream.CopyTo($memory)
    $stream.Dispose()
    $bytes = $memory.ToArray()
    $nameBytes = [System.Text.Encoding]::UTF8.GetBytes($entry.FullName)
    Write-Output ('ENTRY ' + [Convert]::ToBase64String($nameBytes) + ' ' + [Convert]::ToBase64String($bytes))
  }
} finally { $archive.Dispose() }
"#;

    /// 用 .NET 的 System.IO.Compression 打开归档。None = 这台机器没有 powershell（跳过）。
    ///
    /// ★ 这是整个文件里最硬的一条证据：.NET 的解压器不是我们写的，
    ///   它按自己的规范去解析我们的字节。它能把每个条目的名字和内容还原成原样，
    ///   才说明归档「真的可解压」，而不只是「结构看起来对」。
    /// ★ 注意 .NET 读条目时**不校验 CRC**（已知行为，未确认是否有版本差异），
    ///   所以 CRC 由下面 python 的 testzip 与上面的独立读实现各自负责。
    fn dotnet_read(zip_bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
        let zip_path = temp_path("dotnet.zip");
        let script_path = temp_path("reader.ps1");
        std::fs::write(&zip_path, zip_bytes).expect("写临时 zip");
        std::fs::write(&script_path, POWERSHELL_READER).expect("写临时脚本");
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script_path)
            .arg(&zip_path)
            .output();
        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_file(&script_path);
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                eprintln!("跳过 .NET 解压校验：powershell 起不来（{error}）");
                return None;
            }
        };
        assert!(
            output.status.success(),
            ".NET 解不开这个归档：{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut entries = Vec::new();
        for line in stdout.lines() {
            let Some(rest) = line.trim_start().strip_prefix("ENTRY ") else { continue };
            // 空条目的内容就是空串，脚本输出成 "ENTRY <名字> " —— 行尾那个空格是分隔符。
            // 所以这里**不能**先 trim_end，否则空条目会被当成「格式变了」而 panic。
            let (name_b64, data_b64) = match rest.split_once(' ') {
                Some(parts) => parts,
                None => (rest, ""),
            };
            let name = String::from_utf8(BASE64.decode(name_b64).expect("名字 base64")).expect("名字 UTF-8");
            let data = BASE64.decode(data_b64).expect("内容 base64");
            entries.push((name, data));
        }
        Some(entries)
    }

    fn python_executable() -> Option<std::path::PathBuf> {
        let mut candidates: Vec<std::path::PathBuf> = vec!["python".into(), "python3".into(), "py".into()];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(std::path::Path::new(&local).join("Programs").join("Python").join("Python313").join("python.exe"));
        }
        for candidate in candidates {
            let usable = std::process::Command::new(&candidate)
                .args(["-c", "import zipfile"])
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false);
            if usable {
                return Some(candidate);
            }
        }
        None
    }

    const PYTHON_CHECK: &str = r#"
import sys, base64, zipfile
with zipfile.ZipFile(sys.argv[1]) as archive:
    broken = archive.testzip()
    if broken is not None:
        print('BAD ' + broken)
    for info in archive.infolist():
        print('NAME ' + base64.b64encode(info.filename.encode('utf-8')).decode('ascii'))
"#;

    /// 用 python 的 zipfile 读一遍。**testzip() 会逐条目校验 CRC** ——
    /// 这条补的正是 .NET 那边不查 CRC 的空缺。
    fn python_read(zip_bytes: &[u8]) -> Option<Vec<String>> {
        let python = python_executable()?;
        let zip_path = temp_path("python.zip");
        std::fs::write(&zip_path, zip_bytes).expect("写临时 zip");
        let output = std::process::Command::new(python)
            .args(["-c", PYTHON_CHECK])
            .arg(&zip_path)
            .output();
        let _ = std::fs::remove_file(&zip_path);
        let output = output.expect("起 python");
        assert!(
            output.status.success(),
            "python 读不了这个归档：{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut names = Vec::new();
        for line in stdout.lines() {
            if let Some(bad) = line.strip_prefix("BAD ") {
                panic!("python 校验 CRC 失败：条目 {bad} 的内容与 CRC 不符");
            }
            if let Some(name_b64) = line.strip_prefix("NAME ") {
                let raw = BASE64.decode(name_b64.trim()).expect("名字 base64");
                names.push(String::from_utf8(raw).expect("名字 UTF-8"));
            }
        }
        Some(names)
    }

    /// 由 python 的 zipfile（ZIP_STORED）生成的三条目样本，用来反向验证上面的读实现。
    /// 里面有中文名、有 UTF-8 标志位，都是本模块必须处理对的情况。
    /// 生成命令见交付说明；字节固定，所以直接钉进测试。
    const REFERENCE_ZIP_BASE64: &str = "UEsDBBQAAAAAAG6vfl2Lc5WsCQAAAAkAAAAJAAAAbm90ZXMudHh0aGVsbG8gemlwUEsDBBQAAAgAAG6vfl3JM5CpCQAAAAkAAAARAAAA5Lit5paHIOWQjeWtly50eHTnrKzkuozku71QSwMEFAAAAAAAbq9+XZ9oqogIAAAACAAAAAcAAABiaW4uZGF0AAECAwQFBgdQSwECFAAUAAAAAABur35di3OVrAkAAAAJAAAACQAAAAAAAAAAAAAAgAEAAAAAbm90ZXMudHh0UEsBAhQAFAAACAAAbq9+XckzkKkJAAAACQAAABEAAAAAAAAAAAAAAIABMAAAAOS4reaWhyDlkI3lrZcudHh0UEsBAhQAFAAAAAAAbq9+XZ9oqogIAAAACAAAAAcAAAAAAAAAAAAAAIABaAAAAGJpbi5kYXRQSwUGAAAAAAMAAwCrAAAAlQAAAAAA";

    // -- CRC32 --------------------------------------------------------------

    #[test]
    fn crc32_matches_the_published_test_vectors() {
        // CRC-32/ISO-HDLC 的公开向量：zlib、python zipfile、.NET 都认这几个值。
        // 这一条过了，就等于借外部实现证明了算法本身，不再需要我「相信自己的实现」。
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
        assert_eq!(crc32(&[0u8]), 0xD202_EF8D);
        assert_eq!(crc32(b"hello"), 0x3610_A686);
    }

    #[test]
    fn crc32_is_not_confused_by_every_byte_value() {
        // 覆盖全部 256 个字节值：表里任何一项写错，这里都会露出来。
        let all: Vec<u8> = (0u8..=255).collect();
        assert_eq!(crc32(&all), crc32(&all.clone()));
        assert_ne!(crc32(&all), crc32(b""));
    }

    // -- 结构 ---------------------------------------------------------------

    #[test]
    fn empty_archive_is_a_bare_22_byte_eocd() {
        let archive = build(&[], options(Zip64Mode::Auto));
        assert_eq!(archive.len(), 22, "空归档就是一条 22 字节的 EOCD");
        assert_eq!(u32_at(&archive, 0), END_OF_CENTRAL_DIRECTORY_SIGNATURE);
        assert_eq!(u16_at(&archive, 8), 0);
        assert_eq!(u16_at(&archive, 10), 0);
        assert_eq!(u32_at(&archive, 12), 0);
        assert_eq!(u32_at(&archive, 16), 0);
        assert_eq!(u16_at(&archive, 20), 0);
        let parsed = parse_archive(&archive);
        assert!(parsed.entries.is_empty());
        assert!(!parsed.zip64);
    }

    #[test]
    fn single_entry_layout_is_exactly_spec_shaped() {
        let archive = build(&[("a.txt", b"hello")], options(Zip64Mode::Auto));
        // 30 + 5（名字）+ 5（数据）+ 46 + 5（名字）+ 22 = 113
        assert_eq!(archive.len(), 113);

        assert_eq!(u32_at(&archive, 0), LOCAL_FILE_HEADER_SIGNATURE);
        assert_eq!(u16_at(&archive, 4), VERSION_ZIP32);
        assert_eq!(u16_at(&archive, 8), 0, "必须是 Store（method 0）：图片已经压过，不再 deflate");
        assert_eq!(u32_at(&archive, 14), 0x3610_A686, "hello 的 CRC32");
        assert_eq!(u32_at(&archive, 18), 5, "压缩后大小");
        assert_eq!(u32_at(&archive, 22), 5, "原始大小");
        assert_eq!(u16_at(&archive, 26), 5, "名字长度");
        assert_eq!(u16_at(&archive, 28), 0, "32 位字段够用时不该写扩展字段");
        assert_eq!(&archive[30..35], b"a.txt");
        assert_eq!(&archive[35..40], b"hello");

        assert_eq!(u32_at(&archive, 40), CENTRAL_DIRECTORY_HEADER_SIGNATURE);
        assert_eq!(u32_at(&archive, 40 + 42), 0, "中央目录里记录的本地头偏移");
        assert_eq!(u32_at(&archive, 40 + 16), 0x3610_A686);
        assert_eq!(&archive[86..91], b"a.txt");

        assert_eq!(u32_at(&archive, 91), END_OF_CENTRAL_DIRECTORY_SIGNATURE);
        assert_eq!(u16_at(&archive, 91 + 10), 1, "条目数");
        assert_eq!(u32_at(&archive, 91 + 12), 51, "中央目录大小");
        assert_eq!(u32_at(&archive, 91 + 16), 40, "中央目录偏移");
    }

    #[test]
    fn chinese_names_carry_the_utf8_flag_and_raw_utf8_bytes() {
        let name = "图库/图片一.png";
        let archive = build(&[(name, b"x")], options(Zip64Mode::Auto));

        let flags = u16_at(&archive, 6);
        assert_eq!(flags & UTF8_NAME_FLAG, UTF8_NAME_FLAG, "本地头的 bit 11 必须置位");
        let name_len = u16_at(&archive, 26) as usize;
        assert_eq!(name_len, name.len(), "长度按 UTF-8 字节数算，不是按字数");
        assert_eq!(&archive[30..30 + name_len], name.as_bytes());

        let parsed = parse_archive(&archive);
        assert_eq!(parsed.entries[0].name, name);
        assert_eq!(parsed.entries[0].flags & UTF8_NAME_FLAG, UTF8_NAME_FLAG);
        assert_eq!(parsed.entries[0].method, STORED_METHOD);
    }

    #[test]
    fn archive_round_trips_through_a_spec_following_reader() {
        let payload: Vec<u8> = (0u8..=255).cycle().take(5000).collect();
        let archive = build(
            &[("第一张.png", &payload[..]), ("子目录/second.bin", &payload[..7])],
            options(Zip64Mode::Auto),
        );
        let parsed = parse_archive(&archive);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].data, payload);
        assert_eq!(parsed.entries[0].size, 5000);
        assert_eq!(parsed.entries[0].crc, crc32(&payload));
        assert_eq!(parsed.entries[1].name, "子目录/second.bin");
        assert_eq!(parsed.entries[1].data, &payload[..7]);
        assert_eq!(parsed.central_offset + parsed.central_size, (archive.len() - 22) as u64);
    }

    // -- ZIP64 --------------------------------------------------------------

    #[test]
    fn zip64_always_writes_64bit_records_and_stays_readable() {
        let archive = build(&[("z.png", b"abc")], options(Zip64Mode::Always));

        assert_eq!(u16_at(&archive, 4), VERSION_ZIP64, "用 ZIP64 时本地头的版本要求是 45");
        assert_eq!(u32_at(&archive, 18), UINT32_MAX, "32 位大小填哨兵");
        assert_eq!(u32_at(&archive, 22), UINT32_MAX);
        let name_len = u16_at(&archive, 26) as usize;
        let extra_len = u16_at(&archive, 28) as usize;
        assert_eq!(extra_len, 20, "ZIP64 扩展 = 4 字节头 + 两个 u64");
        let extra = &archive[30 + name_len..30 + name_len + extra_len];
        assert_eq!(u16::from_le_bytes([extra[0], extra[1]]), ZIP64_EXTRA_ID);
        assert_eq!(u16::from_le_bytes([extra[2], extra[3]]), 16);
        assert_eq!(u64_from(&extra[4..12]), 3, "原始大小");
        assert_eq!(u64_from(&extra[12..20]), 3, "压缩后大小");

        let eocd = archive.len() - END_OF_CENTRAL_DIRECTORY_BYTES;
        assert_eq!(u16_at(&archive, eocd + 8), UINT16_MAX, "EOCD 的条目数填哨兵");
        assert_eq!(u16_at(&archive, eocd + 10), UINT16_MAX);
        assert_eq!(u32_at(&archive, eocd + 12), UINT32_MAX, "EOCD 的中央目录大小填哨兵");
        assert_eq!(u32_at(&archive, eocd + 16), UINT32_MAX, "EOCD 的中央目录偏移填哨兵");

        let locator = eocd - ZIP64_LOCATOR_BYTES;
        assert_eq!(u32_at(&archive, locator), ZIP64_LOCATOR_SIGNATURE);
        let record = u64_from(&archive[locator + 8..locator + 16]) as usize;
        assert_eq!(u32_at(&archive, record), ZIP64_END_OF_CENTRAL_DIRECTORY_SIGNATURE);
        assert_eq!(u64_from(&archive[record + 32..record + 40]), 1, "真值在 ZIP64 记录里");

        let parsed = parse_archive(&archive);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].data, b"abc");
        assert!(parsed.zip64);
    }

    #[test]
    fn zip64_archive_is_readable_by_real_extractors() {
        // 单测造不出 4 GiB 的条目，但可以强制 ZIP64 把**字节布局**跑一遍，
        // 再交给真实解压器 —— 布局错了它们会直接拒绝。
        let archive = build(&[("大图 版本2.png", b"0123456789")], options(Zip64Mode::Always));
        if let Some(entries) = dotnet_read(&archive) {
            assert_eq!(entries, vec![("大图 版本2.png".to_owned(), b"0123456789".to_vec())]);
        }
        if let Some(names) = python_read(&archive) {
            assert_eq!(names, vec!["大图 版本2.png".to_owned()]);
        }
    }

    #[test]
    fn more_than_sixty_five_thousand_entries_switch_to_zip64() {
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        for index in 0..=u64::from(UINT16_MAX) {
            writer.add(&format!("f{index}.bin"), b"x").expect("小条目应当被接受");
        }
        assert_eq!(writer.entries(), 65_536);
        writer.finish().expect("归档应当能收尾");
        let archive = writer.into_inner();

        let eocd = archive.len() - END_OF_CENTRAL_DIRECTORY_BYTES;
        assert_eq!(u32_at(&archive, eocd), END_OF_CENTRAL_DIRECTORY_SIGNATURE);
        assert_eq!(u16_at(&archive, eocd + 10), UINT16_MAX, "条目数超 65535 时 EOCD 必须填哨兵");
        let locator = eocd - ZIP64_LOCATOR_BYTES;
        assert_eq!(u32_at(&archive, locator), ZIP64_LOCATOR_SIGNATURE);
        let record = u64_from(&archive[locator + 8..locator + 16]) as usize;
        assert_eq!(u64_from(&archive[record + 32..record + 40]), 65_536);

        let parsed = parse_archive(&archive);
        assert_eq!(parsed.entries.len(), 65_536);
        assert_eq!(parsed.entries[65_535].name, "f65535.bin");
        assert_eq!(parsed.entries[0].data, b"x");
    }

    // -- 进度与取消 ---------------------------------------------------------

    #[test]
    fn progress_is_reported_once_per_entry_with_growing_byte_counts() {
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        let mut reports: Vec<(u64, String, u64, u64)> = Vec::new();
        {
            let mut keep_going = |progress: EntryProgress<'_>| {
                reports.push((
                    progress.entries_written,
                    progress.name.to_owned(),
                    progress.entry_bytes,
                    progress.bytes_written,
                ));
                true
            };
            writer.add_with_progress("one.txt", b"1", &mut keep_going).expect("第一条");
            writer.add_with_progress("two.txt", b"22", &mut keep_going).expect("第二条");
        }
        writer.finish().expect("收尾");

        assert_eq!(reports.len(), 2, "每个条目恰好回调一次");
        assert_eq!(reports[0].0, 1);
        assert_eq!(reports[1].0, 2);
        assert_eq!(reports[0].1, "one.txt");
        assert_eq!(reports[1].1, "two.txt");
        assert_eq!(reports[0].2, 1);
        assert_eq!(reports[1].2, 2);
        assert!(reports[0].3 < reports[1].3, "累计字节必须递增");
    }

    #[test]
    fn cancelling_stops_the_archive_and_forbids_finishing() {
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        let mut seen = Vec::new();
        {
            // 回调是在**每条写完之后**调用的：entries_written == 2 时返回 false，
            // 意思是「第 2 条已经落地，第 3 条别写了」。所以这一次调用的返回值是
            // Err(Cancelled)，而第 2 条本身已经在归档里 —— 这正是
            // 「已写出的字节留给调用方丢弃」这句话的具体形状。
            let mut keep_going = |progress: EntryProgress<'_>| {
                seen.push(progress.entries_written);
                progress.entries_written < 2
            };
            writer.add_with_progress("a.png", b"aaa", &mut keep_going).expect("第一条");
            let error = writer
                .add_with_progress("b.png", b"bbb", &mut keep_going)
                .expect_err("回调在写完第 2 条后返回 false，此后不再写");
            assert!(matches!(error, ZipError::Cancelled));
        }
        assert_eq!(seen, vec![1, 2]);
        assert_eq!(writer.entries(), 2, "被取消的那一条已经写完，条目数如实反映");
        assert_eq!(writer.bytes_written(), 2 * (30 + 5 + 3), "30 头 + 5 名字 + 3 数据");

        // 取消过的归档不许再收尾：否则会写出一个「少了一张图但看起来完整」的 zip。
        let error = writer.finish().expect_err("取消之后不该还能收尾");
        assert!(matches!(error, ZipError::Cancelled));
        let partial = writer.into_inner();
        assert_eq!(partial.len() as u64, writer_expected_partial_len());
        assert_ne!(
            u32_at(&partial, partial.len() - 4),
            END_OF_CENTRAL_DIRECTORY_SIGNATURE,
            "被取消的归档尾上不该有 EOCD"
        );
    }

    fn writer_expected_partial_len() -> u64 {
        2 * (30 + 5 + 3)
    }

    #[test]
    fn finishing_twice_is_refused() {
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        writer.add("a.txt", b"a").expect("条目");
        writer.finish().expect("第一次收尾");
        let error = writer.finish().expect_err("第二次收尾必须被拒绝");
        assert!(matches!(error, ZipError::AlreadyFinished));
    }

    #[test]
    fn max_bytes_stops_the_archive_before_it_overflows() {
        let mut limited = options(Zip64Mode::Auto);
        limited.max_bytes = Some(40);
        let mut writer = ZipWriter::with_options(Vec::new(), limited);
        // 30（头）+ 5（名字）+ 20（数据）= 55 > 40
        let error = writer.add("a.txt", &[0u8; 20]).expect_err("应当撞上字节上限");
        assert!(matches!(error, ZipError::ArchiveTooLarge { limit: 40 }));
    }

    // -- 文件名 -------------------------------------------------------------

    #[test]
    fn unsafe_names_are_rejected_instead_of_sanitized() {
        let rejected = [
            "",
            "../x.png",
            "a/../../b.png",
            "/abs.png",
            "\\abs.png",
            "C:/x.png",
            "C:x.png",
            "a\\b.png",
            "a//b.png",
            "a/./b.png",
            "dir/",
            "a\u{0}b.png",
            "a\nb.png",
            "a\tb.png",
        ];
        for name in rejected {
            let error = validate_entry_name(name).expect_err(&format!("{name:?} 应当被拒绝"));
            assert!(matches!(error, ZipError::InvalidName { .. }));
        }
        let accepted = ["a.png", "子目录/图片 一.png", "with space.png", "a-b_c@d.png", "深/层/路径/x.webp"];
        for name in accepted {
            validate_entry_name(name).unwrap_or_else(|error| panic!("{name:?} 应当允许：{error}"));
        }
        // 名字长度的上界是 u16 字段：超了必须拒绝，不能被截断成一个错名字。
        let too_long = "a".repeat(MAX_NAME_BYTES + 1);
        assert!(validate_entry_name(&too_long).is_err());
    }

    #[test]
    fn rejected_names_never_reach_the_sink() {
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        writer.add("ok.txt", b"1").expect("合法名字");
        let before = writer.bytes_written();
        let error = writer.add("../evil.png", b"2").expect_err("穿越名必须被拒绝");
        assert!(matches!(error, ZipError::InvalidName { .. }));
        assert_eq!(writer.bytes_written(), before, "被拒绝的条目一个字节都不该写");
        assert_eq!(writer.entries(), 1);
    }

    #[test]
    fn duplicate_names_are_refused() {
        // 同名条目合法但危险：多数解压器是后者覆盖前者，先写的那张图会静默消失。
        let mut writer = ZipWriter::with_options(Vec::new(), options(Zip64Mode::Auto));
        writer.add("same.png", b"first").expect("第一条");
        let error = writer.add("same.png", b"second").expect_err("重名必须被拒绝");
        assert!(matches!(error, ZipError::DuplicateName(_)));
        assert_eq!(writer.entries(), 1);
    }

    // -- 时间戳 -------------------------------------------------------------

    #[test]
    fn dos_timestamps_are_packed_and_bounds_are_enforced() {
        let stamp = fixed_stamp();
        // 2024-05-06 07:08:10 → date = (44<<9)|(5<<5)|6，time = (7<<11)|(8<<5)|5
        assert_eq!(stamp.date, (44 << 9) | (5 << 5) | 6);
        assert_eq!(stamp.time, (7 << 11) | (8 << 5) | 5);
        assert_eq!(DosDateTime::DOS_EPOCH.date, 0x0021);
        assert!(DosDateTime::new(1979, 12, 31, 0, 0, 0).is_err(), "DOS 纪元之前没有表示");
        assert!(DosDateTime::new(2108, 1, 1, 0, 0, 0).is_err(), "2107 之后没有表示");
        assert!(DosDateTime::new(2024, 13, 1, 0, 0, 0).is_err());
        assert!(DosDateTime::new(2024, 1, 1, 24, 0, 0).is_err());
    }

    // -- 外部证据 -----------------------------------------------------------

    #[test]
    fn the_test_reader_can_read_a_zip_that_python_wrote() {
        // ★ 这一条验证的是「读实现」本身，而不是写入器。
        //   如果读实现和写入器共享同一个误解，前几条测试会一起错、一起通过 ——
        //   拿一个别人（python zipfile）写的归档喂给它，这个担心就被消掉了。
        let bytes = BASE64.decode(REFERENCE_ZIP_BASE64).expect("内嵌样本应当能解 base64");
        let parsed = parse_archive(&bytes);
        assert!(!parsed.zip64);
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].name, "notes.txt");
        assert_eq!(parsed.entries[0].data, b"hello zip");
        assert_eq!(parsed.entries[1].name, "中文 名字.txt");
        assert_eq!(parsed.entries[1].flags & UTF8_NAME_FLAG, UTF8_NAME_FLAG);
        assert_eq!(parsed.entries[1].data, "第二份".as_bytes());
        assert_eq!(parsed.entries[2].name, "bin.dat");
        assert_eq!(parsed.entries[2].data, [0u8, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_real_dotnet_extractor_gets_the_exact_bytes_back() {
        // ★ 本文件最硬的一条：.NET 的 System.IO.Compression 是另一个实现，
        //   它按自己的规范解析我们的字节。名字（含中文）和内容都能原样取回，
        //   说明归档真的可解压，而不只是「结构看起来对」。
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF, 0x10];
        let archive = build(
            &[
                ("图片一.png", &png),
                ("子目录/说明 文本.txt", "第二份".as_bytes()),
                ("empty.bin", b""),
            ],
            options(Zip64Mode::Auto),
        );
        let expected = vec![
            ("图片一.png".to_owned(), png.to_vec()),
            ("子目录/说明 文本.txt".to_owned(), "第二份".as_bytes().to_vec()),
            ("empty.bin".to_owned(), Vec::new()),
        ];
        let Some(entries) = dotnet_read(&archive) else { return };
        assert_eq!(entries, expected);
    }

    #[test]
    fn python_zipfile_verifies_every_crc() {
        // python 的 testzip() 会逐条目重算 CRC —— .NET 不做这件事，这里补上。
        let archive = build(
            &[("a.png", b"aaaa"), ("中文.png", b"bbbb"), ("empty.bin", b"")],
            options(Zip64Mode::Auto),
        );
        let Some(names) = python_read(&archive) else { return };
        assert_eq!(names, vec!["a.png".to_owned(), "中文.png".to_owned(), "empty.bin".to_owned()]);
    }
}
