//! 只读 GIF 的块结构：真实帧数 / 每帧延时 / 画布尺寸（照 dsh-image-gen 的 src/gif-info.ts:1-130）。
//!
//! ★ 为什么要它：接口上的 frame_count 是**用户自述的参数**，不是图里真实的帧数。
//!   用户说「6 帧」而文件只有 3 帧时，现在的代码完全看不出来 —— 界面上写 6、动图只动 3 下，
//!   用户会以为是生成质量的问题。这个模块让那个语义变成「读出来的」。
//! ★ 不解码像素：只沿块长度跳，因为 LZW 数据里可能出现任何字节，
//!   包括伪造的 0x21 0xF9 —— 扫字节模式会被骗，跟块长度走不会。

use thiserror::Error;

/// 从 GIF 里读出来的事实。字段对应 gif-info.ts:7-14 的 GifInfo。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GifInfo {
    /// 真实帧数（= 图像描述符的个数），不是调用方传进来的那个参数。
    pub frame_count: usize,
    /// 每帧延时（毫秒）；没有 Graphic Control Extension 的帧记 0。
    pub delays_ms: Vec<u32>,
    /// 逻辑画布宽度（文件头里的，不是某一帧的）。
    pub width: u16,
    /// 逻辑画布高度。
    pub height: u16,
    /// NETSCAPE2.0 循环次数：None = 没有那个扩展块，Some(0) = 无限循环。
    /// ★ 这是超出 TS 的增量（gif-info.ts 只把它当无意义子块跳过）。加它的理由：
    ///   子块结构反正已经在手上，而「循环几次」是回传诊断时会被问到的一项。
    pub loop_count: Option<u16>,
}

/// 坏文件一律走这里，绝不 panic：这个模块的输入是**别人给的字节**。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GifInfoError {
    #[error("GIF header needs at least 13 bytes")]
    TruncatedHeader,
    #[error("not a GIF: signature is neither GIF87a nor GIF89a")]
    BadSignature,
    #[error("block at byte {offset} is cut off")]
    TruncatedBlock { offset: usize },
    #[error("unknown block id 0x{id:02X} at byte {offset}")]
    UnknownBlock { id: u8, offset: usize },
    #[error("GIF has no complete frame")]
    NoFrames,
    #[error("speed must be a positive, finite number")]
    InvalidSpeed,
}

/// 读帧数 / 延时 / 尺寸。坏文件返回 Err，不 panic。
pub fn read_gif_info(bytes: &[u8]) -> Result<GifInfo, GifInfoError> {
    let mut delays_ms: Vec<u32> = Vec::new();
    let loop_count = walk_gif(bytes, &mut |delay_ms, _| delays_ms.push(delay_ms))?;
    if delays_ms.is_empty() {
        // 骨架完整但一帧都没有：对调用方来说和坏文件一样没法用，但要能和「截断」分开报。
        return Err(GifInfoError::NoFrames);
    }
    Ok(GifInfo {
        frame_count: delays_ms.len(),
        delays_ms,
        width: u16_at(bytes, 6).ok_or(GifInfoError::TruncatedHeader)?,
        height: u16_at(bytes, 8).ok_or(GifInfoError::TruncatedHeader)?,
        loop_count,
    })
}

/// 只想「有就附上、没有就算了」的调用方用这个 ——
/// 对应用法就是 gif-info.ts:17-27 那句「解析失败绝不能连累那张图」。
pub fn read_gif_info_or_none(bytes: &[u8]) -> Option<GifInfo> {
    read_gif_info(bytes).ok()
}

/// 出现次数最多的那个延时（并列时取先出现的）；没有帧就是 0。
/// 照 gif-info.ts:29-36：用「先到先得」的计数，而不是排序后取众数（后者并列时会挑到别的）。
pub fn gif_frame_duration_ms(delays_ms: &[u32]) -> u32 {
    let mut counts: Vec<(u32, usize)> = Vec::new();
    for delay in delays_ms {
        match counts.iter_mut().find(|(value, _)| value == delay) {
            Some((_, count)) => *count += 1,
            None => counts.push((*delay, 1)),
        }
    }
    let mut winner = delays_ms.first().copied().unwrap_or(0);
    let mut winner_count = 0;
    for (value, count) in counts {
        if count > winner_count {
            winner = value;
            winner_count = count;
        }
    }
    winner
}

/// 按倍数重写每一帧的延时（只动延时字段，像素与长度不变）。
///
/// 照 gif-info.ts:48-62 的两条边界：
/// - 浏览器把 0/1 tick 当成 100 ms 播，所以按「实际生效的 10 tick」来缩，而不是从 0 算；
/// - 结果不低于 2 tick —— 低于它就又掉回那条 100 ms 规则，改快了反而变慢。
///
/// 与 TS 的一处差别：speed == 1 时 TS 直接把入参原样返回（同一个引用），
/// 这里返回一份拷贝（Rust 的返回值类型不允许「就是你给我的那个」）。
pub fn retime_gif(bytes: &[u8], speed: f64) -> Result<Vec<u8>, GifInfoError> {
    if !(speed > 0.0) || !speed.is_finite() {
        return Err(GifInfoError::InvalidSpeed);
    }
    if speed == 1.0 {
        return Ok(bytes.to_vec());
    }
    let mut delay_offsets: Vec<usize> = Vec::new();
    walk_gif(bytes, &mut |_delay_ms, delay_offset| {
        if let Some(offset) = delay_offset {
            delay_offsets.push(offset);
        }
    })?;
    let mut out = bytes.to_vec();
    for offset in delay_offsets {
        let ticks = u16_at(bytes, offset).ok_or(GifInfoError::TruncatedBlock { offset })?;
        let effective = if ticks <= 1 { 10.0 } else { f64::from(ticks) };
        let next = (effective / speed).round().clamp(2.0, 65535.0) as u16;
        out[offset] = (next & 0xFF) as u8;
        out[offset + 1] = (next >> 8) as u8;
    }
    Ok(out)
}

/// 沿块长度走一遍。Ok 的值是 NETSCAPE2.0 的循环次数（没有该块就是 None）。
///
/// 处理到的块（对应 gif-info.ts:64-121）：
/// - 文件头 GIF87a / GIF89a + 逻辑屏幕描述符；
/// - 0x21 扩展：0xF9 图形控制（取延时）、0xFF 应用扩展（NETSCAPE2.0 取循环次数）、
///   以及其它标签（0xFE 注释、0x01 明文等）一律按子块长度跳过去 —— 不认识也能安全跳过，
///   因为扩展的通用结构就是「子块串 + 0x00」；
/// - 0x2C 图像描述符：局部色表 + LZW 最小码长 + 数据子块；
/// - 0x3B 文件结束。
/// 其余块标识一律 UnknownBlock：那是文件真的坏了，硬跳过只会读出错误的帧数。
fn walk_gif(
    bytes: &[u8],
    on_frame: &mut impl FnMut(u32, Option<usize>),
) -> Result<Option<u16>, GifInfoError> {
    if bytes.len() < 13 {
        return Err(GifInfoError::TruncatedHeader);
    }
    let signature = &bytes[0..6];
    if signature != b"GIF87a" && signature != b"GIF89a" {
        return Err(GifInfoError::BadSignature);
    }
    let mut offset = 13 + color_table_bytes(bytes[10]);
    let mut pending_delay_ms = 0u32;
    let mut pending_delay_offset: Option<usize> = None;
    let mut loop_count: Option<u16> = None;
    while offset < bytes.len() {
        match bytes[offset] {
            // 文件结束。缺这个字节也当完整（浏览器解码器就容忍），
            // 但被截断的块不算 —— 这两者的差别是 TS 明说的（gif-info.ts:69-71）。
            0x3B => return Ok(loop_count),
            0x21 => {
                let label = peek(bytes, offset + 1).ok_or(GifInfoError::TruncatedBlock {
                    offset,
                })?;
                let mut cursor = offset + 2;
                let mut first = true;
                let mut is_netscape = false;
                loop {
                    let size = usize::from(
                        peek(bytes, cursor).ok_or(GifInfoError::TruncatedBlock { offset: cursor })?,
                    );
                    if size == 0 {
                        break;
                    }
                    if first {
                        if label == 0xF9 && size >= 3 {
                            let delay_offset = cursor + 2;
                            let ticks = u16_at(bytes, delay_offset).ok_or(
                                GifInfoError::TruncatedBlock {
                                    offset: delay_offset,
                                },
                            )?;
                            pending_delay_offset = Some(delay_offset);
                            pending_delay_ms = u32::from(ticks) * 10;
                        }
                        // ★ 光有 size >= 11 不够：size 是块自己声明的长度，文件可能就断在这里。
                        //   少了这一条，坏文件会让切片越界 panic —— 那正是这个模块最不该做的事。
                        if label == 0xFF
                            && size >= 11
                            && cursor + 12 <= bytes.len()
                            && bytes[cursor + 1..cursor + 12] == *b"NETSCAPE2.0"
                        {
                            is_netscape = true;
                        }
                    }
                    // NETSCAPE2.0 的循环次数藏在下一个子块里：[0x03, 0x01, lo, hi]。
                    if is_netscape && size >= 3 && peek(bytes, cursor + 1) == Some(0x01) {
                        loop_count = u16_at(bytes, cursor + 2);
                    }
                    first = false;
                    cursor += 1 + size;
                }
                offset = cursor + 1;
            }
            0x2C => {
                if offset + 10 > bytes.len() {
                    return Err(GifInfoError::TruncatedBlock { offset });
                }
                let mut cursor = offset + 10 + color_table_bytes(bytes[offset + 9]);
                cursor += 1; // LZW 最小码长
                loop {
                    let size = usize::from(
                        peek(bytes, cursor).ok_or(GifInfoError::TruncatedBlock { offset: cursor })?,
                    );
                    if size == 0 {
                        break;
                    }
                    cursor += 1 + size;
                }
                on_frame(pending_delay_ms, pending_delay_offset);
                pending_delay_ms = 0;
                pending_delay_offset = None;
                offset = cursor + 1;
            }
            id => return Err(GifInfoError::UnknownBlock { id, offset }),
        }
    }
    Ok(loop_count)
}

fn peek(bytes: &[u8], index: usize) -> Option<u8> {
    bytes.get(index).copied()
}

/// 小端 u16。TS 那边用 ?? 0 兜底，这里返回 Option 让调用点自己决定算不算坏文件 ——
/// 头部那两个字节在 len >= 13 之后必然存在，而延时字段不该悄悄变成 0。
fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from(peek(bytes, offset)?) | (u16::from(peek(bytes, offset + 1)?) << 8))
}

/// 由打包字节声明的色表字节数；无表为 0（gif-info.ts:127-130）。
fn color_table_bytes(packed: u8) -> usize {
    if packed & 0x80 == 0 {
        0
    } else {
        3 * (1 << ((packed & 0x07) + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一份最小 GIF：无色表，每帧一个 GCE + 一个图像描述符 + 一个 LZW 数据子块。
    fn build_gif(width: u16, height: u16, delays_ticks: &[u16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GIF89a");
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0x00, 0x00, 0x00]); // 无色表 / 背景色 / 宽高比
        for ticks in delays_ticks {
            // 0x21 0xF9 0x04 <packed> <lo> <hi> <transparent> 0x00
            bytes.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00]);
            bytes.extend_from_slice(&ticks.to_le_bytes());
            bytes.extend_from_slice(&[0x00, 0x00]);
            // 0x2C + 左/上/宽/高 + 打包字节（无局部色表）
            bytes.extend_from_slice(&[0x2C, 0, 0, 0, 0]);
            bytes.extend_from_slice(&width.to_le_bytes());
            bytes.extend_from_slice(&height.to_le_bytes());
            bytes.push(0x00);
            // LZW 最小码长 0x02，数据子块 [0x02 0x4C 0x01]，0x00 终止
            bytes.extend_from_slice(&[0x02, 0x02, 0x4C, 0x01, 0x00]);
        }
        bytes.push(0x3B);
        bytes
    }

    /// 在文件头之后插入 NETSCAPE2.0 应用扩展（循环次数块）。
    fn insert_netscape(bytes: &mut Vec<u8>, loops: u16) {
        let mut extension = vec![0x21, 0xFF, 0x0B];
        extension.extend_from_slice(b"NETSCAPE2.0");
        extension.extend_from_slice(&[0x03, 0x01]);
        extension.extend_from_slice(&loops.to_le_bytes());
        extension.push(0x00);
        bytes.splice(13..13, extension);
    }

    #[test]
    fn reads_frame_count_delays_and_canvas_size() {
        let bytes = build_gif(320, 240, &[10, 20, 10]);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.frame_count, 3);
        // ticks * 10 ms（gif-info.ts:94）
        assert_eq!(info.delays_ms, vec![100, 200, 100]);
        assert_eq!((info.width, info.height), (320, 240));
        assert_eq!(info.loop_count, None);
    }

    #[test]
    fn a_frame_without_a_control_extension_reports_zero_delay() {
        // 去掉第一帧的 GCE：延时应当是 0，而不是沿用上一帧的值。
        let mut bytes = build_gif(4, 4, &[10]);
        bytes.drain(13..21);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.delays_ms, vec![0]);
    }

    #[test]
    fn reads_the_netscape_loop_count() {
        let mut bytes = build_gif(8, 8, &[5]);
        insert_netscape(&mut bytes, 0);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.frame_count, 1);
        assert_eq!(info.loop_count, Some(0));

        let mut once = build_gif(8, 8, &[5]);
        insert_netscape(&mut once, 1);
        assert_eq!(read_gif_info(&once).unwrap().loop_count, Some(1));
    }

    #[test]
    fn accepts_gif87a_and_skips_a_global_color_table() {
        let mut bytes = build_gif(2, 2, &[3]);
        bytes[0..6].copy_from_slice(b"GIF87a");
        // 声称有 4 色全局色表（打包字节 0x81 → 0x80 有表 + 0x01 → 4 色 → 12 字节）
        bytes[10] = 0x81;
        let table: Vec<u8> = vec![0; 12];
        bytes.splice(13..13, table);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.frame_count, 1);
        assert_eq!(info.delays_ms, vec![30]);
    }

    #[test]
    fn skips_unknown_extension_labels_by_sub_block_length() {
        // 注释扩展（0xFE）：不认识它的语义，但子块结构是通用的，跳过即可。
        let mut bytes = build_gif(2, 2, &[7]);
        let mut comment = vec![0x21, 0xFE, 0x03];
        comment.extend_from_slice(b"hi!");
        comment.push(0x00);
        bytes.splice(13..13, comment);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.frame_count, 1);
    }

    #[test]
    fn a_fake_control_extension_inside_pixel_data_is_not_counted() {
        // 把 0x21 0xF9 塞进 LZW 数据里 —— 跟字节模式扫的实现会数出 2 帧，跟块长度走的不会。
        let mut bytes = build_gif(2, 2, &[4]);
        // 文件尾是 [0x02 0x02 0x4C 0x01 0x00 0x3B]：从末尾数第 4 字节起就是数据子块里的两个像素字节。
        let position = bytes.len() - 4;
        bytes.splice(position..position + 2, [0x21u8, 0xF9]);
        let info = read_gif_info(&bytes).expect("intact gif");
        assert_eq!(info.frame_count, 1);
    }

    #[test]
    fn a_missing_trailer_is_tolerated() {
        let mut bytes = build_gif(2, 2, &[4]);
        assert_eq!(bytes.pop(), Some(0x3B));
        assert_eq!(read_gif_info(&bytes).expect("trailer is optional").frame_count, 1);
    }

    #[test]
    fn a_cut_block_is_an_error_not_a_panic() {
        let mut bytes = build_gif(2, 2, &[4]);
        bytes.truncate(13 + 8 + 6); // 图像描述符只到一半
        assert!(matches!(
            read_gif_info(&bytes),
            Err(GifInfoError::TruncatedBlock { .. })
        ));
    }

    #[test]
    fn a_short_file_is_reported_as_a_truncated_header() {
        assert_eq!(read_gif_info(b"GIF89a"), Err(GifInfoError::TruncatedHeader));
        assert_eq!(read_gif_info(b""), Err(GifInfoError::TruncatedHeader));
    }

    #[test]
    fn a_wrong_signature_is_reported() {
        let mut bytes = build_gif(2, 2, &[4]);
        bytes[0..6].copy_from_slice(b"GIF90a");
        assert_eq!(read_gif_info(&bytes), Err(GifInfoError::BadSignature));
    }

    #[test]
    fn an_unknown_block_id_is_reported() {
        let mut bytes = build_gif(2, 2, &[4]);
        bytes.insert(13, 0x99);
        assert_eq!(
            read_gif_info(&bytes),
            Err(GifInfoError::UnknownBlock { id: 0x99, offset: 13 })
        );
    }

    #[test]
    fn a_gif_without_frames_is_reported() {
        let mut bytes = build_gif(2, 2, &[]);
        bytes.push(0x3B);
        assert_eq!(read_gif_info(&bytes), Err(GifInfoError::NoFrames));
    }

    #[test]
    fn lenient_reader_swallows_bad_files() {
        assert!(read_gif_info_or_none(b"not a gif").is_none());
        assert!(read_gif_info_or_none(&build_gif(2, 2, &[5])).is_some());
    }

    #[test]
    fn the_most_common_delay_wins_and_ties_go_to_the_first() {
        assert_eq!(gif_frame_duration_ms(&[100, 200, 200, 300]), 200);
        assert_eq!(gif_frame_duration_ms(&[100, 200]), 100);
        assert_eq!(gif_frame_duration_ms(&[]), 0);
    }

    #[test]
    fn retime_rewrites_delays_without_changing_the_length() {
        let bytes = build_gif(2, 2, &[20, 20]);
        let faster = retime_gif(&bytes, 2.0).expect("valid speed");
        assert_eq!(faster.len(), bytes.len());
        let info = read_gif_info(&faster).expect("still a gif");
        assert_eq!(info.delays_ms, vec![100, 100]);
    }

    #[test]
    fn retime_clamps_short_delays_to_two_ticks() {
        // 1 tick 实际按 10 tick 播，增速后也不能掉到 2 tick 以下（否则又按 100 ms 播）。
        let bytes = build_gif(2, 2, &[1]);
        let faster = retime_gif(&bytes, 20.0).expect("valid speed");
        let info = read_gif_info(&faster).expect("still a gif");
        assert_eq!(info.delays_ms, vec![20]); // 2 ticks
    }

    #[test]
    fn retime_at_one_x_returns_the_same_bytes() {
        let bytes = build_gif(2, 2, &[7]);
        assert_eq!(retime_gif(&bytes, 1.0).unwrap(), bytes);
    }

    #[test]
    fn retime_rejects_non_positive_and_non_finite_speeds() {
        let bytes = build_gif(2, 2, &[7]);
        for speed in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(retime_gif(&bytes, speed), Err(GifInfoError::InvalidSpeed));
        }
    }

    #[test]
    fn retime_refuses_a_broken_gif() {
        assert_eq!(retime_gif(b"nope", 2.0), Err(GifInfoError::TruncatedHeader));
    }
}
