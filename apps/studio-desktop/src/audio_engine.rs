//! 纯 Rust 零第三方依赖原生 48kHz 立体声实时音频引擎。
//!
//! 同时服务于桌面端两大创作工作台：
//! - **MIDI 编曲工坊**：钢琴卷帘低延迟实时点键试听、和弦预览与多复音合成演奏；
//! - **视频工坊**：A1 音轨 WAV/PCM 跟随播放头同步有声预览、区间循环与实时立体声 VU 电平表。
//!
//! 架构要点：
//! 1. Windows 平台直接绑定系统 `winmm.dll`（`waveOut*`），以 4 块 1024 帧（≈21.3ms/块）环形缓冲区
//!    在独立后台混音线程 `studio-audio-engine` 中流式输出 48kHz / 16-bit / 立体声 PCM；
//! 2. 当运行于无声卡环境（如无头沙箱）或非 Windows 平台时，自动优雅降级为静默虚拟实时时钟混音模式，
//!    绝不 panic 或阻塞，同时继续精确推进播放头并实时更新 `AudioMeter` 供 UI 动效渲染；
//! 3. 所有面向 UI 的控制方法均以 `&self` 暴露，内部状态由 `Arc<SharedState>` 与无锁原子镜像保护，
//!    保证 egui 高刷主线程读取电平表和播放位置零阻塞。

use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_4, PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 引擎统一内部混音与硬件输出采样率（48 kHz）。
pub const SAMPLE_RATE: u32 = 48_000;
/// 输出声道数（立体声）。
pub const CHANNELS: u16 = 2;
/// 硬件 PCM 输出位深（16-bit signed）。
pub const BITS_PER_SAMPLE: u16 = 16;
/// 单次混音块帧数（1024 帧 @ 48kHz ≈ 21.33ms）。
pub const BLOCK_FRAMES: usize = 1024;
/// WinMM 环形缓冲区槽位数。
pub const RING_BUFFERS: usize = 4;
/// 内置多复音合成器最大并发声部数。
pub const MAX_POLYPHONY: usize = 32;

const INV_SAMPLE_RATE: f32 = 1.0 / (SAMPLE_RATE as f32);
const NO_CLIP_POS_SENTINEL: u64 = u64::MAX;
const IDLE_SILENCE_BLOCKS: u32 = 24; // 约 0.51 秒连续静音后进入低功耗休眠
const METER_RMS_DECAY: f32 = 0.68;
const METER_PEAK_DECAY: f32 = 0.78;
const METER_FLOOR: f32 = 1.0e-5;
const DEFAULT_MASTER_VOLUME: f32 = 0.85;

// ─────────────────────────────── 音色定义 ───────────────────────────────

/// 内置实时合成器的 8 种音色（与后端 MIDI 引擎命名一一对应）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AudioSynthInstrument {
    #[default]
    MoonlightPiano,
    CelestaBox,
    WarmPad,
    ElectricPiano,
    PluckHarp,
    SynthBass,
    StringEnsemble,
    DrumKit,
}

impl AudioSynthInstrument {
    /// 全部 8 种内置音色有序列表。
    pub const ALL: [Self; 8] = [
        Self::MoonlightPiano,
        Self::CelestaBox,
        Self::WarmPad,
        Self::ElectricPiano,
        Self::PluckHarp,
        Self::SynthBass,
        Self::StringEnsemble,
        Self::DrumKit,
    ];

    /// 标准 kebab-case 标识，与后端协议保持一致。
    pub const fn slug(self) -> &'static str {
        match self {
            Self::MoonlightPiano => "moonlight-piano",
            Self::CelestaBox => "celesta-box",
            Self::WarmPad => "warm-pad",
            Self::ElectricPiano => "electric-piano",
            Self::PluckHarp => "pluck-harp",
            Self::SynthBass => "synth-bass",
            Self::StringEnsemble => "string-ensemble",
            Self::DrumKit => "drum-kit",
        }
    }

    /// 面向 UI 展示的中文音色名称。
    pub const fn label(self) -> &'static str {
        match self {
            Self::MoonlightPiano => "月光钢琴",
            Self::CelestaBox => "星辰八音盒",
            Self::WarmPad => "云雾暖韵 Pad",
            Self::ElectricPiano => "月下电钢",
            Self::PluckHarp => "拨弦竖琴",
            Self::SynthBass => "深海合成贝斯",
            Self::StringEnsemble => "弦乐合奏",
            Self::DrumKit => "标准鼓组",
        }
    }

    /// 宽容解析各种命名风格（kebab-case / snake_case / PascalCase / 常用简称）。
    pub fn from_slug(slug: &str) -> Self {
        let mut normalized = String::with_capacity(slug.len());
        for ch in slug.chars() {
            if ch.is_ascii_alphanumeric() {
                normalized.push(ch.to_ascii_lowercase());
            }
        }
        match normalized.as_str() {
            "moonlightpiano" | "piano" | "grandpiano" | "acousticpiano" | "moonlight" => {
                Self::MoonlightPiano
            }
            "celestabox" | "celesta" | "musicbox" | "glockenspiel" | "bell" => Self::CelestaBox,
            "warmpad" | "pad" | "synthpad" | "ambientpad" | "atmosphere" => Self::WarmPad,
            "electricpiano" | "epiano" | "ep" | "rhodes" | "wurlitzer" => Self::ElectricPiano,
            "pluckharp" | "harp" | "pluck" | "guzheng" | "koto" | "pizzicato" => Self::PluckHarp,
            "synthbass" | "bass" | "subbass" | "electricbass" | "deepbass" => Self::SynthBass,
            "stringensemble" | "strings" | "string" | "orchestra" | "violin" | "cello" => {
                Self::StringEnsemble
            }
            "drumkit" | "drums" | "drum" | "percussion" | "kit" | "gmkit" => Self::DrumKit,
            _ => Self::MoonlightPiano,
        }
    }
}

// ─────────────────────────────── WAV / PCM 缓冲解码 ───────────────────────────────

/// 解码并统一重采样后的 48kHz 立体声浮点音频缓冲。
#[derive(Clone, Debug)]
pub struct AudioBuffer {
    /// 采样率（经 `decode_wav_pcm` 统一为 48000 Hz）。
    pub sample_rate: u32,
    /// 声道数（经 `decode_wav_pcm` 统一为 2 立体声）。
    pub channels: u16,
    /// 立体声交错采样 `[L0, R0, L1, R1, ...]`，值域严格位于 `[-1.0, 1.0]`。
    pub samples: Vec<f32>,
    /// 音频总时长（毫秒）。
    pub duration_ms: u64,
}

impl AudioBuffer {
    /// 返回立体声帧总数。
    pub fn frame_count(&self) -> usize {
        self.samples.len() / (CHANNELS as usize)
    }

    /// 缓冲是否不含任何有效帧。
    pub fn is_empty(&self) -> bool {
        self.frame_count() == 0
    }
}

#[derive(Clone, Copy, Debug)]
enum WavSampleFormat {
    PcmU8,
    PcmI16,
    PcmI24,
    PcmI32,
    Float32,
    Float64,
}

#[derive(Clone, Copy, Debug)]
struct WavFormatChunk {
    channels: u16,
    sample_rate: u32,
    sample_format: WavSampleFormat,
    bytes_per_sample: usize,
}

/// 纯 Rust 零依赖 RIFF/WAVE 解码器，自动跳过 `LIST`/`JUNK`/`fact` 等未知 chunk，
/// 支持 8-bit / 16-bit / 24-bit / 32-bit PCM 及 32-bit / 64-bit IEEE Float，
/// 支持单声道/立体声（以及多声道下混），并线性重采样至 48000Hz 立体声 `AudioBuffer`。
pub fn decode_wav_pcm(bytes: &[u8]) -> Result<AudioBuffer, String> {
    if bytes.len() < 12 {
        return Err("WAV 数据过短，无法解析 RIFF 头".to_string());
    }
    if &bytes[0..4] != b"RIFF" {
        return Err("无效的 WAV 文件头：缺少 RIFF 标识".to_string());
    }
    if &bytes[8..12] != b"WAVE" {
        return Err("无效的 WAV 文件头：缺少 WAVE 格式标识".to_string());
    }

    let mut offset: usize = 12;
    let mut fmt_info: Option<WavFormatChunk> = None;
    let mut data_slice: Option<&[u8]> = None;

    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            // 如果已拿到完整 fmt 与 data，忽略末尾孤立尾字节；否则视作损坏头
            if fmt_info.is_some() && data_slice.is_some() {
                break;
            }
            return Err(format!("WAV chunk 头部截断（偏移 {offset}）"));
        }

        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        offset += 8;

        let remaining = bytes.len() - offset;
        let payload_len = if chunk_id == b"data" && chunk_size == (u32::MAX as usize) {
            // 流式工具（如 FFmpeg pipe）可能将 data 尺寸写为 0xFFFF_FFFF，按剩余有效字节解析
            remaining
        } else if chunk_size > remaining {
            return Err(format!(
                "WAV chunk `{}` 声明长度 {} 超出文件剩余字节 {}",
                String::from_utf8_lossy(chunk_id),
                chunk_size,
                remaining
            ));
        } else {
            chunk_size
        };

        let payload = &bytes[offset..offset + payload_len];
        match chunk_id {
            b"fmt " => {
                fmt_info = Some(parse_wav_fmt_chunk(payload)?);
            }
            b"data" => {
                data_slice = Some(payload);
            }
            _ => {
                // 跳过 LIST / JUNK / fact / bext / INFO 等所有扩展元数据 chunk
            }
        }

        // RIFF 规范要求奇数长度 chunk 后紧跟 1 字节零填充对齐到偶边界
        let padded = payload_len.saturating_add(payload_len & 1);
        offset = offset.saturating_add(padded);
    }

    let fmt = fmt_info.ok_or_else(|| "WAV 文件缺少必需的 `fmt ` chunk".to_string())?;
    let data = data_slice.ok_or_else(|| "WAV 文件缺少必需的 `data` chunk".to_string())?;

    let frame_stride = fmt.bytes_per_sample * (fmt.channels as usize);
    if frame_stride == 0 {
        return Err("WAV 帧字节步长为 0".to_string());
    }
    let src_frames = data.len() / frame_stride;
    if src_frames == 0 {
        return Ok(AudioBuffer {
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
            samples: Vec::new(),
            duration_ms: 0,
        });
    }

    // 先解码为源采样率的立体声交错 f32
    let mut src_stereo = Vec::with_capacity(src_frames * 2);
    for frame_idx in 0..src_frames {
        let base = frame_idx * frame_stride;
        let (left, right) = if fmt.channels == 1 {
            let s = decode_one_sample(&data[base..base + fmt.bytes_per_sample], fmt.sample_format);
            (s, s)
        } else {
            let l = decode_one_sample(&data[base..base + fmt.bytes_per_sample], fmt.sample_format);
            let r_off = base + fmt.bytes_per_sample;
            let r = decode_one_sample(&data[r_off..r_off + fmt.bytes_per_sample], fmt.sample_format);
            (l, r)
        };
        src_stereo.push(sanitize_sample(left));
        src_stereo.push(sanitize_sample(right));
    }

    let samples = if fmt.sample_rate == SAMPLE_RATE {
        src_stereo
    } else {
        resample_stereo_linear(&src_stereo, fmt.sample_rate, SAMPLE_RATE)
    };

    let dst_frames = samples.len() / 2;
    let duration_ms = frames_to_ms(dst_frames);

    Ok(AudioBuffer {
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
        samples,
        duration_ms,
    })
}

fn parse_wav_fmt_chunk(payload: &[u8]) -> Result<WavFormatChunk, String> {
    if payload.len() < 16 {
        return Err(format!("WAV `fmt ` chunk 过短（{} 字节，至少需要 16 字节）", payload.len()));
    }
    let raw_format = u16::from_le_bytes([payload[0], payload[1]]);
    let channels = u16::from_le_bytes([payload[2], payload[3]]);
    let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);

    if channels == 0 || channels > 16 {
        return Err(format!("不支持的 WAV 声道数：{channels}"));
    }
    if !(1_000..=384_000).contains(&sample_rate) {
        return Err(format!("不支持的 WAV 采样率：{sample_rate} Hz"));
    }

    // 兼容 WAVE_FORMAT_EXTENSIBLE (0xFFFE)
    let format_tag = if raw_format == 0xFFFE {
        if payload.len() < 40 {
            return Err("WAVE_FORMAT_EXTENSIBLE 的 `fmt ` chunk 长度不足 40 字节".to_string());
        }
        u16::from_le_bytes([payload[24], payload[25]])
    } else {
        raw_format
    };

    let (sample_format, bytes_per_sample) = match (format_tag, bits_per_sample) {
        (1, 8) => (WavSampleFormat::PcmU8, 1),
        (1, 16) => (WavSampleFormat::PcmI16, 2),
        (1, 24) => (WavSampleFormat::PcmI24, 3),
        (1, 32) => (WavSampleFormat::PcmI32, 4),
        (3, 32) => (WavSampleFormat::Float32, 4),
        (3, 64) => (WavSampleFormat::Float64, 8),
        _ => {
            return Err(format!(
                "不支持的 WAV 编码格式：format_tag=0x{format_tag:04x}, bits_per_sample={bits_per_sample}"
            ));
        }
    };

    Ok(WavFormatChunk {
        channels,
        sample_rate,
        sample_format,
        bytes_per_sample,
    })
}

#[inline]
fn decode_one_sample(slice: &[u8], format: WavSampleFormat) -> f32 {
    match format {
        WavSampleFormat::PcmU8 => (slice[0] as f32 - 128.0) / 128.0,
        WavSampleFormat::PcmI16 => {
            let v = i16::from_le_bytes([slice[0], slice[1]]);
            (v as f32) / 32768.0
        }
        WavSampleFormat::PcmI24 => {
            let sign = if (slice[2] & 0x80) != 0 { 0xFF } else { 0x00 };
            let v = i32::from_le_bytes([slice[0], slice[1], slice[2], sign]);
            (v as f32) / 8_388_608.0
        }
        WavSampleFormat::PcmI32 => {
            let v = i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            (v as f32) / 2_147_483_648.0
        }
        WavSampleFormat::Float32 => f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
        WavSampleFormat::Float64 => f64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]) as f32,
    }
}

/// 线性插值重采样：将立体声交错缓冲从 `src_rate` 精准转换到 `dst_rate`。
fn resample_stereo_linear(src_stereo: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    let src_frames = src_stereo.len() / 2;
    if src_frames == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return src_stereo.to_vec();
    }

    let dst_frames = ((src_frames as u128) * (dst_rate as u128) + ((src_rate as u128) / 2))
        / (src_rate as u128);
    let dst_frames = dst_frames.max(1) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);

    let step = (src_rate as f64) / (dst_rate as f64);
    let max_idx = src_frames - 1;

    for dst_idx in 0..dst_frames {
        let src_pos = (dst_idx as f64) * step;
        let i0 = (src_pos.floor() as usize).min(max_idx);
        let i1 = (i0 + 1).min(max_idx);
        let frac = (src_pos - (i0 as f64)).clamp(0.0, 1.0) as f32;
        let inv = 1.0 - frac;

        let l = src_stereo[i0 * 2] * inv + src_stereo[i1 * 2] * frac;
        let r = src_stereo[i0 * 2 + 1] * inv + src_stereo[i1 * 2 + 1] * frac;
        out.push(sanitize_sample(l));
        out.push(sanitize_sample(r));
    }

    out
}

#[inline]
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn soft_limit(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    sample.tanh().clamp(-1.0, 1.0)
}

#[inline]
fn ms_to_frames(ms: u64) -> usize {
    (((ms as u128) * (SAMPLE_RATE as u128)) / 1000) as usize
}

#[inline]
fn frames_to_ms(frames: usize) -> u64 {
    (((frames as u128) * 1000) / (SAMPLE_RATE as u128)) as u64
}

// ─────────────────────────────── 实时电平表 ───────────────────────────────

/// 引擎实时输出立体声 VU 电平表与运行状态快照。
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioMeter {
    pub left_rms: f32,
    pub right_rms: f32,
    pub left_peak: f32,
    pub right_peak: f32,
    pub active_voices: usize,
    pub device_ready: bool,
}

// ─────────────────────────────── 多复音合成器 ───────────────────────────────

#[derive(Clone, Copy, Debug)]
struct AdsrParams {
    attack_s: f32,
    decay_s: f32,
    sustain: f32,
    release_s: f32,
}

#[derive(Clone, Copy, Debug)]
struct SynthVoice {
    active: bool,
    seq: u64,
    instrument: AudioSynthInstrument,
    pitch: u8,
    freq: f32,
    gain: f32,
    pan_l: f32,
    pan_r: f32,
    hold_s: f32,
    age_s: f32,
    env: f32,
    release_start_env: f32,
    in_release: bool,
    adsr: AdsrParams,
    phase: f32,
    phase2: f32,
    phase3: f32,
    lfo_phase: f32,
    lp_state: f32,
    hp_prev_in: f32,
    hp_state: f32,
    rng_state: u32,
}

impl Default for SynthVoice {
    fn default() -> Self {
        Self {
            active: false,
            seq: 0,
            instrument: AudioSynthInstrument::MoonlightPiano,
            pitch: 60,
            freq: 261.6256,
            gain: 0.0,
            pan_l: 0.7071,
            pan_r: 0.7071,
            hold_s: 0.2,
            age_s: 0.0,
            env: 0.0,
            release_start_env: 0.0,
            in_release: false,
            adsr: AdsrParams {
                attack_s: 0.004,
                decay_s: 0.25,
                sustain: 0.3,
                release_s: 0.35,
            },
            phase: 0.0,
            phase2: 0.0,
            phase3: 0.0,
            lfo_phase: 0.0,
            lp_state: 0.0,
            hp_prev_in: 0.0,
            hp_state: 0.0,
            rng_state: 0x1357_9BDF,
        }
    }
}

impl SynthVoice {
    fn trigger(
        &mut self,
        seq: u64,
        instrument: AudioSynthInstrument,
        pitch: u8,
        velocity: u8,
        duration_ms: u32,
        pan: f32,
    ) {
        let vel = (velocity.clamp(1, 127) as f32) / 127.0;
        // 音乐化力度曲线，轻奏细腻、重奏饱满
        let gain = 0.28 * vel.powf(1.35);
        let pan_clamped = pan.clamp(-1.0, 1.0);
        let angle = (pan_clamped + 1.0) * FRAC_PI_4;

        let midi_freq = 440.0 * 2.0_f32.powf(((pitch.min(127) as f32) - 69.0) / 12.0);
        let freq = midi_freq.clamp(24.0, 12_000.0);
        let adsr = instrument_adsr(instrument, pitch);

        let min_hold = match instrument {
            AudioSynthInstrument::DrumKit => 0.025,
            AudioSynthInstrument::WarmPad | AudioSynthInstrument::StringEnsemble => 0.08,
            _ => 0.03,
        };
        let hold_s = ((duration_ms as f32) * 0.001).clamp(min_hold, 12.0);

        self.active = true;
        self.seq = seq;
        self.instrument = instrument;
        self.pitch = pitch;
        self.freq = freq;
        self.gain = gain;
        self.pan_l = angle.cos();
        self.pan_r = angle.sin();
        self.hold_s = hold_s;
        self.age_s = 0.0;
        self.env = 0.0;
        self.release_start_env = 0.0;
        self.in_release = false;
        self.adsr = adsr;
        self.phase = 0.0;
        self.phase2 = 0.0;
        self.phase3 = 0.0;
        self.lfo_phase = ((seq % 17) as f32) * 0.37;
        self.lp_state = 0.0;
        self.hp_prev_in = 0.0;
        self.hp_state = 0.0;
        // 确定性种子：既自然随机又让 DSP 单测结果完全可复现
        self.rng_state = ((seq as u32).wrapping_mul(0x9E37_79B1))
            ^ ((pitch as u32).wrapping_mul(0x85EB_CA6B))
            ^ 0x243F_6A88;
        if self.rng_state == 0 {
            self.rng_state = 0xA5A5_5A5A;
        }
    }

    #[inline]
    fn next_noise(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        // 映射到 [-1.0, 1.0]
        ((x as i32) as f32) / (i32::MAX as f32)
    }

    #[inline]
    fn advance_envelope(&mut self) -> f32 {
        let t = self.age_s;
        if !self.in_release && t >= self.hold_s {
            self.in_release = true;
            self.release_start_env = self.env;
        }

        if !self.in_release {
            if t < self.adsr.attack_s {
                self.env = (t / self.adsr.attack_s).clamp(0.0, 1.0);
            } else {
                let dt = t - self.adsr.attack_s;
                let decay_factor = (-dt / self.adsr.decay_s.max(0.002)).exp();
                self.env = self.adsr.sustain + (1.0 - self.adsr.sustain) * decay_factor;
            }
        } else {
            let rt = t - self.hold_s;
            let rel_ratio = rt / self.adsr.release_s.max(0.005);
            if rel_ratio >= 1.0 {
                self.env = 0.0;
                self.active = false;
            } else {
                // 平滑余弦曲线释放，杜绝尾音阶跃爆音
                let smooth = 0.5 * (1.0 + (PI * rel_ratio).cos());
                self.env = self.release_start_env * smooth;
            }
        }
        self.env
    }

    #[inline]
    fn render_sample(&mut self) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }

        let env = self.advance_envelope();
        if !self.active {
            return (0.0, 0.0);
        }

        let t = self.age_s;
        self.age_s += INV_SAMPLE_RATE;

        let (mono_l, mono_r) = match self.instrument {
            AudioSynthInstrument::MoonlightPiano => {
                let inc = TAU * self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_tau(self.phase + inc);
                self.phase2 = wrap_tau(self.phase2 + inc * 1.0012);
                let bright = (-t * 5.0).exp();
                let h1 = self.phase.sin();
                let h2 = (self.phase * 2.0).sin() * (0.42 * (0.35 + 0.65 * bright));
                let h3 = (self.phase * 3.0).sin() * (0.20 * bright);
                let h4 = (self.phase2 * 4.0).sin() * (0.09 * bright * bright);
                let hammer = self.next_noise() * (-t * 140.0).exp() * 0.12;
                let sig = (h1 * 0.72 + h2 + h3 + h4 + hammer) * 0.85;
                (sig, sig)
            }
            AudioSynthInstrument::CelestaBox => {
                let inc = TAU * self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_tau(self.phase + inc);
                self.phase2 = wrap_tau(self.phase2 + inc * 2.756);
                self.phase3 = wrap_tau(self.phase3 + inc * 5.404);
                let shimmer = (-t * 9.0).exp();
                let body = self.phase.sin() * 0.78 + (self.phase * 2.0).sin() * 0.25 * (-t * 3.5).exp();
                let chime = self.phase2.sin() * 0.24 * shimmer + self.phase3.sin() * 0.10 * shimmer;
                let sig = (body + chime) * 0.82;
                (sig, sig)
            }
            AudioSynthInstrument::WarmPad => {
                self.lfo_phase = wrap_tau(self.lfo_phase + TAU * 0.45 * INV_SAMPLE_RATE);
                let lfo = self.lfo_phase.sin();
                let inc = self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_unit(self.phase + inc * 0.996);
                self.phase2 = wrap_unit(self.phase2 + inc);
                self.phase3 = wrap_unit(self.phase3 + inc * 1.004);

                let saw1 = soft_saw(self.phase);
                let saw2 = soft_saw(self.phase2);
                let saw3 = soft_saw(self.phase3);
                let raw_l = (saw1 * 0.55 + saw2 * 0.45) * 0.7;
                let raw_r = (saw3 * 0.55 + saw2 * 0.45) * 0.7;

                let cutoff = (0.04 + 0.035 * (0.5 + 0.5 * lfo)).clamp(0.015, 0.22);
                self.lp_state += cutoff * (0.5 * (raw_l + raw_r) - self.lp_state);
                let width = (raw_l - raw_r) * 0.22;
                (self.lp_state + width, self.lp_state - width)
            }
            AudioSynthInstrument::ElectricPiano => {
                let inc = TAU * self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_tau(self.phase + inc);
                self.phase2 = wrap_tau(self.phase2 + inc * 14.0);
                self.lfo_phase = wrap_tau(self.lfo_phase + TAU * 4.4 * INV_SAMPLE_RATE);

                let mod_index = 1.6 * (-t * 14.0).exp();
                let body = (self.phase + (self.phase * 2.0).sin() * (0.35 * (-t * 4.0).exp())).sin();
                let tine = self.phase2.sin() * 0.14 * mod_index;
                let trem = 0.88 + 0.12 * self.lfo_phase.sin();
                let trem_r = 0.88 - 0.12 * self.lfo_phase.sin();
                let base = (body * 0.82 + tine) * 0.9;
                (base * trem, base * trem_r)
            }
            AudioSynthInstrument::PluckHarp => {
                let inc = self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_unit(self.phase + inc);
                self.phase2 = wrap_unit(self.phase2 + inc * 2.002);
                let bright = (-t * 11.0).exp();
                let raw = soft_saw(self.phase) * 0.58
                    + triangle_wave(self.phase) * 0.42
                    + (self.phase2 * TAU).sin() * 0.18 * bright;
                // 拨弦高频迅速衰减
                let alpha = (0.06 + 0.55 * bright).clamp(0.04, 0.65);
                self.lp_state += alpha * (raw - self.lp_state);
                let sig = self.lp_state * 0.95;
                (sig, sig)
            }
            AudioSynthInstrument::SynthBass => {
                let inc = self.freq * INV_SAMPLE_RATE;
                self.phase = wrap_unit(self.phase + inc);
                self.phase2 = wrap_unit(self.phase2 + inc * 0.5); // 扎实子低频
                let sub = (self.phase * TAU).sin();
                let square = if self.phase < 0.5 { 0.8 } else { -0.8 };
                let saw = soft_saw(self.phase);
                let raw = square * 0.45 + saw * 0.45 + (self.phase2 * TAU).sin() * 0.25;
                let filter_env = (-t * 15.0).exp();
                let cutoff = (0.05 + 0.28 * filter_env).clamp(0.04, 0.42);
                self.lp_state += cutoff * (raw - self.lp_state);
                let sig = (sub * 0.55 + self.lp_state * 0.65) * 0.9;
                (sig, sig)
            }
            AudioSynthInstrument::StringEnsemble => {
                self.lfo_phase = wrap_tau(self.lfo_phase + TAU * 5.2 * INV_SAMPLE_RATE);
                let vib_depth = ((t - 0.12).max(0.0) * 2.5).min(1.0) * 0.0045;
                let vib = 1.0 + self.lfo_phase.sin() * vib_depth;
                let inc = self.freq * vib * INV_SAMPLE_RATE;
                self.phase = wrap_unit(self.phase + inc * 0.995);
                self.phase2 = wrap_unit(self.phase2 + inc * 1.000);
                self.phase3 = wrap_unit(self.phase3 + inc * 1.0055);

                let ensemble_l = (soft_saw(self.phase) + soft_saw(self.phase2) * 0.8) * 0.45;
                let ensemble_r = (soft_saw(self.phase3) + soft_saw(self.phase2) * 0.8) * 0.45;
                self.lp_state += 0.14 * (0.5 * (ensemble_l + ensemble_r) - self.lp_state);
                let diff = (ensemble_l - ensemble_r) * 0.28;
                (self.lp_state + diff, self.lp_state - diff)
            }
            AudioSynthInstrument::DrumKit => {
                let s = self.render_drum_sample(t);
                (s, s)
            }
        };

        let amp = env * self.gain;
        (mono_l * amp * self.pan_l, mono_r * amp * self.pan_r)
    }

    fn render_drum_sample(&mut self, t: f32) -> f32 {
        match self.pitch {
            // Bass Drum / Kick (GM 35, 36)
            35 | 36 => {
                let sweep_freq = 44.0 + 125.0 * (-t * 36.0).exp();
                self.phase = wrap_tau(self.phase + TAU * sweep_freq * INV_SAMPLE_RATE);
                let body = self.phase.sin() * (-t * 7.5).exp();
                let click = self.next_noise() * (-t * 220.0).exp() * 0.25;
                (body * 1.25 + click).tanh()
            }
            // Snare / Side Stick / Hand Clap (GM 37..=40)
            37..=40 => {
                let body_freq = 185.0 + 65.0 * (-t * 45.0).exp();
                self.phase = wrap_tau(self.phase + TAU * body_freq * INV_SAMPLE_RATE);
                let body = self.phase.sin() * (-t * 18.0).exp() * 0.65;
                let noise = self.highpass_noise(0.72) * (-t * 14.0).exp() * 0.95;
                body + noise
            }
            // Closed / Pedal Hi-Hat (GM 42, 44)
            42 | 44 => {
                let metal = self.metallic_cluster(3400.0);
                let noise = self.highpass_noise(0.88);
                (metal * 0.45 + noise * 0.75) * (-t * 42.0).exp()
            }
            // Open Hi-Hat / Crash / Ride Cymbals (GM 46, 49, 51, 52, 55, 57)
            46 | 49 | 51 | 52 | 55 | 57 => {
                let metal = self.metallic_cluster(2600.0);
                let noise = self.highpass_noise(0.84);
                let decay = if self.pitch == 46 { 7.5 } else { 3.8 };
                (metal * 0.50 + noise * 0.65) * (-t * decay).exp()
            }
            // Toms (GM 41, 43, 45, 47, 48, 50)
            41 | 43 | 45 | 47 | 48 | 50 => {
                let base_freq = 72.0 + ((self.pitch - 41) as f32) * 14.0;
                let sweep = base_freq + base_freq * 0.6 * (-t * 24.0).exp();
                self.phase = wrap_tau(self.phase + TAU * sweep * INV_SAMPLE_RATE);
                let body = self.phase.sin() * (-t * 8.5).exp();
                let stick = self.next_noise() * (-t * 150.0).exp() * 0.18;
                body * 1.05 + stick
            }
            // 其余打击乐器（牛铃、沙锤、木鱼等）按音高自适应生成清晰瞬态
            _ => {
                let base_freq = (180.0 + ((self.pitch % 24) as f32) * 32.0).clamp(160.0, 1400.0);
                self.phase = wrap_tau(self.phase + TAU * base_freq * INV_SAMPLE_RATE);
                self.phase2 = wrap_tau(self.phase2 + TAU * (base_freq * 1.49) * INV_SAMPLE_RATE);
                let tone = (self.phase.sin() * 0.65 + self.phase2.sin() * 0.35) * (-t * 16.0).exp();
                let noise = self.highpass_noise(0.80) * (-t * 32.0).exp() * 0.35;
                tone + noise
            }
        }
    }

    #[inline]
    fn highpass_noise(&mut self, alpha: f32) -> f32 {
        let x = self.next_noise();
        let y = alpha * (self.hp_state + x - self.hp_prev_in);
        self.hp_prev_in = x;
        self.hp_state = y;
        y
    }

    #[inline]
    fn metallic_cluster(&mut self, base_hz: f32) -> f32 {
        self.phase = wrap_unit(self.phase + base_hz * INV_SAMPLE_RATE);
        self.phase2 = wrap_unit(self.phase2 + base_hz * 1.447 * INV_SAMPLE_RATE);
        self.phase3 = wrap_unit(self.phase3 + base_hz * 1.883 * INV_SAMPLE_RATE);
        let s1 = if self.phase < 0.5 { 1.0 } else { -1.0 };
        let s2 = if self.phase2 < 0.5 { 1.0 } else { -1.0 };
        let s3 = if self.phase3 < 0.5 { 1.0 } else { -1.0 };
        (s1 + s2 + s3) * (1.0 / 3.0)
    }
}

fn instrument_adsr(instrument: AudioSynthInstrument, pitch: u8) -> AdsrParams {
    match instrument {
        AudioSynthInstrument::MoonlightPiano => AdsrParams {
            attack_s: 0.004,
            decay_s: 0.28,
            sustain: 0.26,
            release_s: 0.38,
        },
        AudioSynthInstrument::CelestaBox => AdsrParams {
            attack_s: 0.002,
            decay_s: 0.32,
            sustain: 0.08,
            release_s: 0.45,
        },
        AudioSynthInstrument::WarmPad => AdsrParams {
            attack_s: 0.14,
            decay_s: 0.30,
            sustain: 0.78,
            release_s: 0.52,
        },
        AudioSynthInstrument::ElectricPiano => AdsrParams {
            attack_s: 0.003,
            decay_s: 0.30,
            sustain: 0.36,
            release_s: 0.34,
        },
        AudioSynthInstrument::PluckHarp => AdsrParams {
            attack_s: 0.002,
            decay_s: 0.22,
            sustain: 0.06,
            release_s: 0.36,
        },
        AudioSynthInstrument::SynthBass => AdsrParams {
            attack_s: 0.003,
            decay_s: 0.14,
            sustain: 0.56,
            release_s: 0.11,
        },
        AudioSynthInstrument::StringEnsemble => AdsrParams {
            attack_s: 0.095,
            decay_s: 0.22,
            sustain: 0.82,
            release_s: 0.42,
        },
        AudioSynthInstrument::DrumKit => {
            let release_s = match pitch {
                42 | 44 => 0.06,
                46 | 49 | 51 | 52 | 55 | 57 => 0.55,
                _ => 0.24,
            };
            AdsrParams {
                attack_s: 0.0008,
                decay_s: 0.12,
                sustain: 0.45,
                release_s,
            }
        }
    }
}

#[inline]
fn wrap_tau(x: f32) -> f32 {
    if x >= TAU {
        x - TAU * (x / TAU).floor()
    } else {
        x
    }
}

#[inline]
fn wrap_unit(x: f32) -> f32 {
    if x >= 1.0 {
        x - x.floor()
    } else {
        x
    }
}

#[inline]
fn soft_saw(phase_unit: f32) -> f32 {
    // 带轻微正弦柔化的锯齿，降低高频刺耳混叠
    let raw = 2.0 * phase_unit - 1.0;
    raw * 0.72 + (phase_unit * TAU).sin() * 0.28
}

#[inline]
fn triangle_wave(phase_unit: f32) -> f32 {
    1.0 - 4.0 * (phase_unit - 0.5).abs()
}

// ─────────────────────────────── 确定性混音核心 ───────────────────────────────

#[derive(Clone, Debug)]
struct ClipPlayback {
    buffer: Arc<AudioBuffer>,
    frame_pos: usize,
    volume: f32,
    loop_range: Option<(usize, usize)>,
    playing: bool,
}

/// 纯同步、确定性混音核心（零 OS 依赖，可直接用于单测与离线验证）。
struct MixerCore {
    voices: [SynthVoice; MAX_POLYPHONY],
    next_seq: u64,
    clips: HashMap<String, Arc<AudioBuffer>>,
    active_clip: Option<ClipPlayback>,
    master_volume: f32,
    meter: AudioMeter,
}

impl MixerCore {
    fn new() -> Self {
        Self {
            voices: [SynthVoice::default(); MAX_POLYPHONY],
            next_seq: 1,
            clips: HashMap::new(),
            active_clip: None,
            master_volume: DEFAULT_MASTER_VOLUME,
            meter: AudioMeter::default(),
        }
    }

    fn trigger_note(
        &mut self,
        instrument: AudioSynthInstrument,
        pitch: u8,
        velocity: u8,
        duration_ms: u32,
        pan: f32,
    ) {
        if velocity == 0 {
            return;
        }
        let slot_idx = self.pick_voice_slot();
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.voices[slot_idx].trigger(seq, instrument, pitch, velocity, duration_ms, pan);
        self.meter.active_voices = self.count_active_voices();
    }

    fn pick_voice_slot(&self) -> usize {
        // 1. 优先找空闲槽位
        if let Some(idx) = self.voices.iter().position(|v| !v.active) {
            return idx;
        }
        // 2. 其次抢占处于 Release 阶段且包络最小的槽位
        if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.in_release)
            .min_by(|(_, a), (_, b)| {
                a.env
                    .total_cmp(&b.env)
                    .then_with(|| a.seq.cmp(&b.seq))
            })
        {
            return idx;
        }
        // 3. 全部处于演奏中时，抢占最早触发（最旧）的槽位
        self.voices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| v.seq)
            .map(|(idx, _)| idx)
            .unwrap_or(0)
    }

    fn count_active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active).count()
    }

    fn load_clip_buffer(&mut self, clip_key: &str, buffer: AudioBuffer) -> u64 {
        let duration_ms = buffer.duration_ms;
        self.clips.insert(clip_key.to_string(), Arc::new(buffer));
        duration_ms
    }

    fn unload_clip(&mut self, clip_key: &str) -> bool {
        self.clips.remove(clip_key).is_some()
    }

    fn has_clip(&self, clip_key: &str) -> bool {
        self.clips.contains_key(clip_key)
    }

    fn play_clip(
        &mut self,
        clip_key: &str,
        start_ms: u64,
        volume: f32,
        loop_range_ms: Option<(u64, u64)>,
    ) {
        let Some(buffer) = self.clips.get(clip_key).cloned() else {
            self.active_clip = None;
            return;
        };
        let total_frames = buffer.frame_count();
        if total_frames == 0 {
            self.active_clip = None;
            return;
        }

        let loop_range = loop_range_ms.and_then(|(start_l, end_l)| {
            let lo = ms_to_frames(start_l).min(total_frames);
            let hi = ms_to_frames(end_l).min(total_frames);
            if hi > lo { Some((lo, hi)) } else { None }
        });

        let mut frame_pos = ms_to_frames(start_ms).min(total_frames);
        let mut playing = true;
        if let Some((lo, hi)) = loop_range {
            if frame_pos >= hi {
                frame_pos = lo;
            }
        } else if frame_pos >= total_frames {
            playing = false;
        }

        self.active_clip = Some(ClipPlayback {
            buffer,
            frame_pos,
            volume: volume.clamp(0.0, 2.0),
            loop_range,
            playing,
        });
    }

    fn seek_clip(&mut self, position_ms: u64) {
        if let Some(clip) = self.active_clip.as_mut() {
            let total_frames = clip.buffer.frame_count();
            let target = ms_to_frames(position_ms).min(total_frames);
            if let Some((lo, hi)) = clip.loop_range {
                clip.frame_pos = if target >= hi { lo } else { target };
            } else {
                clip.frame_pos = target;
                if target >= total_frames {
                    clip.playing = false;
                }
            }
        }
    }

    fn set_clip_volume(&mut self, volume: f32) {
        if let Some(clip) = self.active_clip.as_mut() {
            clip.volume = volume.clamp(0.0, 2.0);
        }
    }

    fn stop_clip(&mut self) {
        if let Some(clip) = self.active_clip.as_mut() {
            clip.playing = false;
        }
    }

    fn stop_all(&mut self) {
        for voice in &mut self.voices {
            voice.active = false;
            voice.env = 0.0;
        }
        if let Some(clip) = self.active_clip.as_mut() {
            clip.playing = false;
        }
        self.meter.active_voices = 0;
    }

    fn set_master_volume(&mut self, volume: f32) {
        self.master_volume = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            DEFAULT_MASTER_VOLUME
        };
    }

    fn clip_position_ms(&self) -> Option<u64> {
        self.active_clip
            .as_ref()
            .map(|clip| frames_to_ms(clip.frame_pos))
    }

    fn is_clip_playing(&self) -> bool {
        self.active_clip.as_ref().is_some_and(|clip| clip.playing)
    }

    fn has_active_sources(&self) -> bool {
        self.is_clip_playing() || self.voices.iter().any(|v| v.active)
    }

    fn meter_is_silent(&self) -> bool {
        self.meter.left_rms <= METER_FLOOR
            && self.meter.right_rms <= METER_FLOOR
            && self.meter.left_peak <= METER_FLOOR
            && self.meter.right_peak <= METER_FLOOR
    }

    /// 渲染一个立体声交错 f32 块（`out_stereo.len() == frames * 2`），
    /// 并同步更新 `AudioMeter`。返回本块是否仍存在活跃声源或未衰减完毕的能量。
    fn render_block(&mut self, out_stereo: &mut [f32]) -> bool {
        let frames = out_stereo.len() / 2;
        if frames == 0 {
            return false;
        }
        out_stereo.fill(0.0);

        // 1. 混入所有活跃合成器复音
        for voice in &mut self.voices {
            if !voice.active {
                continue;
            }
            for frame_idx in 0..frames {
                if !voice.active {
                    break;
                }
                let (l, r) = voice.render_sample();
                out_stereo[frame_idx * 2] += l;
                out_stereo[frame_idx * 2 + 1] += r;
            }
        }

        // 2. 混入当前正在播放的 WAV/PCM 音轨（支持无缝区间循环）
        if let Some(clip) = self.active_clip.as_mut()
            && clip.playing
        {
            let total_frames = clip.buffer.frame_count();
            let src = &clip.buffer.samples;
            let vol = clip.volume;

            for frame_idx in 0..frames {
                if let Some((lo, hi)) = clip.loop_range {
                    if clip.frame_pos >= hi {
                        clip.frame_pos = lo;
                    }
                } else if clip.frame_pos >= total_frames {
                    clip.playing = false;
                    break;
                }

                let idx = clip.frame_pos * 2;
                out_stereo[frame_idx * 2] += src[idx] * vol;
                out_stereo[frame_idx * 2 + 1] += src[idx + 1] * vol;
                clip.frame_pos += 1;

                if let Some((lo, hi)) = clip.loop_range {
                    if clip.frame_pos >= hi {
                        clip.frame_pos = lo;
                    }
                } else if clip.frame_pos >= total_frames {
                    clip.playing = false;
                    break;
                }
            }
        }

        // 3. 主总线音量、防削波软限幅及块级 RMS / Peak 计算
        let master = self.master_volume;
        let mut sum_sq_l: f32 = 0.0;
        let mut sum_sq_r: f32 = 0.0;
        let mut peak_l: f32 = 0.0;
        let mut peak_r: f32 = 0.0;

        for frame_idx in 0..frames {
            let l = soft_limit(out_stereo[frame_idx * 2] * master);
            let r = soft_limit(out_stereo[frame_idx * 2 + 1] * master);
            out_stereo[frame_idx * 2] = l;
            out_stereo[frame_idx * 2 + 1] = r;

            let al = l.abs();
            let ar = r.abs();
            sum_sq_l += l * l;
            sum_sq_r += r * r;
            if al > peak_l {
                peak_l = al;
            }
            if ar > peak_r {
                peak_r = ar;
            }
        }

        let inv_frames = 1.0 / (frames as f32);
        let rms_l = (sum_sq_l * inv_frames).sqrt().clamp(0.0, 1.0);
        let rms_r = (sum_sq_r * inv_frames).sqrt().clamp(0.0, 1.0);

        self.meter.left_rms = smooth_meter_value(self.meter.left_rms, rms_l, METER_RMS_DECAY);
        self.meter.right_rms = smooth_meter_value(self.meter.right_rms, rms_r, METER_RMS_DECAY);
        self.meter.left_peak = smooth_meter_value(self.meter.left_peak, peak_l, METER_PEAK_DECAY);
        self.meter.right_peak = smooth_meter_value(self.meter.right_peak, peak_r, METER_PEAK_DECAY);
        self.meter.active_voices = self.count_active_voices();

        self.has_active_sources() || !self.meter_is_silent()
    }
}

#[inline]
fn smooth_meter_value(prev: f32, current: f32, decay: f32) -> f32 {
    let next = if current >= prev {
        current
    } else {
        (prev * decay).max(current)
    };
    if next < METER_FLOOR { 0.0 } else { next.clamp(0.0, 1.0) }
}

// ─────────────────────────────── 跨线程共享状态 ───────────────────────────────

struct SharedAtomics {
    left_rms_bits: AtomicU32,
    right_rms_bits: AtomicU32,
    left_peak_bits: AtomicU32,
    right_peak_bits: AtomicU32,
    active_voices: AtomicUsize,
    device_ready: AtomicBool,
    clip_playing: AtomicBool,
    clip_pos_ms: AtomicU64,
    master_volume_bits: AtomicU32,
    shutdown: AtomicBool,
}

impl SharedAtomics {
    fn new() -> Self {
        Self {
            left_rms_bits: AtomicU32::new(0.0_f32.to_bits()),
            right_rms_bits: AtomicU32::new(0.0_f32.to_bits()),
            left_peak_bits: AtomicU32::new(0.0_f32.to_bits()),
            right_peak_bits: AtomicU32::new(0.0_f32.to_bits()),
            active_voices: AtomicUsize::new(0),
            device_ready: AtomicBool::new(false),
            clip_playing: AtomicBool::new(false),
            clip_pos_ms: AtomicU64::new(NO_CLIP_POS_SENTINEL),
            master_volume_bits: AtomicU32::new(DEFAULT_MASTER_VOLUME.to_bits()),
            shutdown: AtomicBool::new(false),
        }
    }

    fn publish_meter(&self, meter: AudioMeter) {
        self.left_rms_bits
            .store(meter.left_rms.to_bits(), Ordering::Relaxed);
        self.right_rms_bits
            .store(meter.right_rms.to_bits(), Ordering::Relaxed);
        self.left_peak_bits
            .store(meter.left_peak.to_bits(), Ordering::Relaxed);
        self.right_peak_bits
            .store(meter.right_peak.to_bits(), Ordering::Relaxed);
        self.active_voices
            .store(meter.active_voices, Ordering::Relaxed);
    }

    fn publish_clip_state(&self, playing: bool, pos_ms: Option<u64>) {
        self.clip_playing.store(playing, Ordering::Relaxed);
        self.clip_pos_ms
            .store(pos_ms.unwrap_or(NO_CLIP_POS_SENTINEL), Ordering::Relaxed);
    }

    fn snapshot_meter(&self) -> AudioMeter {
        AudioMeter {
            left_rms: f32::from_bits(self.left_rms_bits.load(Ordering::Relaxed)),
            right_rms: f32::from_bits(self.right_rms_bits.load(Ordering::Relaxed)),
            left_peak: f32::from_bits(self.left_peak_bits.load(Ordering::Relaxed)),
            right_peak: f32::from_bits(self.right_peak_bits.load(Ordering::Relaxed)),
            active_voices: self.active_voices.load(Ordering::Relaxed),
            device_ready: self.device_ready.load(Ordering::Relaxed),
        }
    }
}

struct SharedState {
    mixer: Mutex<MixerCore>,
    atomics: SharedAtomics,
    wake_seq: Mutex<u64>,
    wake_cv: Condvar,
}

impl SharedState {
    fn new() -> Self {
        Self {
            mixer: Mutex::new(MixerCore::new()),
            atomics: SharedAtomics::new(),
            wake_seq: Mutex::new(0),
            wake_cv: Condvar::new(),
        }
    }

    fn notify_worker(&self) {
        if let Ok(mut seq) = self.wake_seq.lock() {
            *seq = seq.wrapping_add(1);
            self.wake_cv.notify_all();
        }
    }

    fn wait_for_activity(&self, timeout: Duration) {
        if let Ok(guard) = self.wake_seq.lock() {
            if self.atomics.shutdown.load(Ordering::Acquire) {
                return;
            }
            let _ = self.wake_cv.wait_timeout(guard, timeout);
        }
    }
}

// ─────────────────────────────── Windows WinMM 后端 ───────────────────────────────

#[cfg(windows)]
mod winmm_backend {
    use super::{BITS_PER_SAMPLE, BLOCK_FRAMES, CHANNELS, RING_BUFFERS, SAMPLE_RATE};
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::ptr::{self, addr_of};

    type HWaveOut = *mut c_void;
    type MmResult = u32;

    const WAVE_MAPPER: u32 = u32::MAX;
    const WAVE_FORMAT_PCM: u16 = 1;
    const CALLBACK_NULL: u32 = 0x0000_0000;
    const MMSYSERR_NOERROR: MmResult = 0;
    const WHDR_DONE: u32 = 0x0000_0001;
    const WHDR_PREPARED: u32 = 0x0000_0002;

    /// Win32 `WAVEFORMATEX`（各字段在 x86 / x86_64 下均零内部空洞，偏移与 `mmsystem.h` 完全一致）。
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(crate) struct WaveFormatEx {
        pub(crate) w_format_tag: u16,
        pub(crate) n_channels: u16,
        pub(crate) n_samples_per_sec: u32,
        pub(crate) n_avg_bytes_per_sec: u32,
        pub(crate) n_block_align: u16,
        pub(crate) w_bits_per_sample: u16,
        pub(crate) cb_size: u16,
    }

    /// Win32 `WAVEHDR`（在 64 位 Windows 下自然对齐总长 48 字节、零空洞；32 位下 32 字节、零空洞）。
    #[repr(C)]
    pub(crate) struct WaveHdr {
        pub(crate) lp_data: *mut u8,
        pub(crate) dw_buffer_length: u32,
        pub(crate) dw_bytes_recorded: u32,
        pub(crate) dw_user: usize,
        pub(crate) dw_flags: u32,
        pub(crate) dw_loops: u32,
        pub(crate) lp_next: *mut WaveHdr,
        pub(crate) reserved: usize,
    }

    impl WaveHdr {
        fn zeroed() -> Self {
            Self {
                lp_data: ptr::null_mut(),
                dw_buffer_length: 0,
                dw_bytes_recorded: 0,
                dw_user: 0,
                dw_flags: 0,
                dw_loops: 0,
                lp_next: ptr::null_mut(),
                reserved: 0,
            }
        }
    }

    // 编译期静态核验 Windows ABI 结构体偏移，彻底杜绝字段错位导致的 UB
    const _: () = {
        assert!(offset_of!(WaveFormatEx, w_format_tag) == 0);
        assert!(offset_of!(WaveFormatEx, n_channels) == 2);
        assert!(offset_of!(WaveFormatEx, n_samples_per_sec) == 4);
        assert!(offset_of!(WaveFormatEx, n_avg_bytes_per_sec) == 8);
        assert!(offset_of!(WaveFormatEx, n_block_align) == 12);
        assert!(offset_of!(WaveFormatEx, w_bits_per_sample) == 14);
        assert!(offset_of!(WaveFormatEx, cb_size) == 16);

        #[cfg(target_pointer_width = "64")]
        {
            assert!(size_of::<WaveHdr>() == 48);
            assert!(offset_of!(WaveHdr, lp_data) == 0);
            assert!(offset_of!(WaveHdr, dw_buffer_length) == 8);
            assert!(offset_of!(WaveHdr, dw_bytes_recorded) == 12);
            assert!(offset_of!(WaveHdr, dw_user) == 16);
            assert!(offset_of!(WaveHdr, dw_flags) == 24);
            assert!(offset_of!(WaveHdr, dw_loops) == 28);
            assert!(offset_of!(WaveHdr, lp_next) == 32);
            assert!(offset_of!(WaveHdr, reserved) == 40);
        }

        #[cfg(target_pointer_width = "32")]
        {
            assert!(size_of::<WaveHdr>() == 32);
            assert!(offset_of!(WaveHdr, lp_data) == 0);
            assert!(offset_of!(WaveHdr, dw_buffer_length) == 4);
            assert!(offset_of!(WaveHdr, dw_bytes_recorded) == 8);
            assert!(offset_of!(WaveHdr, dw_user) == 12);
            assert!(offset_of!(WaveHdr, dw_flags) == 16);
            assert!(offset_of!(WaveHdr, dw_loops) == 20);
            assert!(offset_of!(WaveHdr, lp_next) == 24);
            assert!(offset_of!(WaveHdr, reserved) == 28);
        }
    };

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveOutOpen(
            phwo: *mut HWaveOut,
            u_device_id: u32,
            pwfx: *const WaveFormatEx,
            dw_callback: usize,
            dw_instance: usize,
            fdw_open: u32,
        ) -> MmResult;
        fn waveOutPrepareHeader(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutUnprepareHeader(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutWrite(hwo: HWaveOut, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveOutReset(hwo: HWaveOut) -> MmResult;
        fn waveOutClose(hwo: HWaveOut) -> MmResult;
    }

    struct WaveSlot {
        /// 堆固定分配的 `WAVEHDR` 裸指针，防止结构体移动破坏驱动持有的地址。
        hdr: *mut WaveHdr,
        /// 堆固定分配的立体声 16-bit PCM 缓冲。
        pcm: Box<[i16]>,
        in_flight: bool,
        prepared: bool,
    }

    pub(crate) struct WinMmOutput {
        handle: HWaveOut,
        slots: [WaveSlot; RING_BUFFERS],
        next_slot: usize,
    }

    impl WinMmOutput {
        /// 尝试打开默认音频输出设备；无声卡或初始化失败时返回 `None` 供上层优雅降级。
        pub(crate) fn try_open() -> Option<Self> {
            let block_align = CHANNELS * (BITS_PER_SAMPLE / 8);
            let format = WaveFormatEx {
                w_format_tag: WAVE_FORMAT_PCM,
                n_channels: CHANNELS,
                n_samples_per_sec: SAMPLE_RATE,
                n_avg_bytes_per_sec: SAMPLE_RATE * (block_align as u32),
                n_block_align: block_align,
                w_bits_per_sample: BITS_PER_SAMPLE,
                cb_size: 0,
            };

            let mut handle: HWaveOut = ptr::null_mut();
            // SAFETY: `handle` 与 `format` 均为有效栈地址，采用无回调（CALLBACK_NULL）轮询模式。
            let res = unsafe {
                waveOutOpen(
                    &mut handle,
                    WAVE_MAPPER,
                    &format,
                    0,
                    0,
                    CALLBACK_NULL,
                )
            };
            if res != MMSYSERR_NOERROR || handle.is_null() {
                return None;
            }

            let samples_per_block = BLOCK_FRAMES * (CHANNELS as usize);
            let slots = std::array::from_fn(|_| WaveSlot {
                hdr: Box::into_raw(Box::new(WaveHdr::zeroed())),
                pcm: vec![0i16; samples_per_block].into_boxed_slice(),
                in_flight: false,
                prepared: false,
            });

            Some(Self {
                handle,
                slots,
                next_slot: 0,
            })
        }

        /// 回收所有驱动已播完（`WHDR_DONE`）的缓冲槽位，返回当前仍在播放队列中的块数。
        pub(crate) fn reclaim_completed(&mut self) -> usize {
            let mut active = 0usize;
            for slot in &mut self.slots {
                if !slot.in_flight {
                    continue;
                }
                // SAFETY: `slot.hdr` 由本结构独占分配且生命周期覆盖整个播放过程；
                // 使用 volatile 读取驱动在后台线程更新的 `dw_flags`。
                let flags = unsafe { ptr::read_volatile(addr_of!((*slot.hdr).dw_flags)) };
                if (flags & WHDR_DONE) != 0 {
                    if slot.prepared {
                        // SAFETY: 驱动已置位 WHDR_DONE，可安全解除 header 准备状态。
                        unsafe {
                            let _ = waveOutUnprepareHeader(
                                self.handle,
                                slot.hdr,
                                size_of::<WaveHdr>() as u32,
                            );
                        }
                        slot.prepared = false;
                    }
                    slot.in_flight = false;
                } else {
                    active += 1;
                }
            }
            active
        }

        /// 按环形顺序寻找下一个空闲槽位（若全部在飞则返回 `None`）。
        pub(crate) fn next_free_slot(&mut self) -> Option<usize> {
            for offset in 0..RING_BUFFERS {
                let idx = (self.next_slot + offset) % RING_BUFFERS;
                if !self.slots[idx].in_flight {
                    self.next_slot = (idx + 1) % RING_BUFFERS;
                    return Some(idx);
                }
            }
            None
        }

        /// 将 `[-1.0, 1.0]` 立体声浮点块量化为 16-bit PCM 并提交至指定槽位播放。
        pub(crate) fn submit_block(&mut self, slot_idx: usize, stereo_f32: &[f32]) -> bool {
            let slot = &mut self.slots[slot_idx];
            if slot.in_flight {
                return false;
            }

            let count = slot.pcm.len().min(stereo_f32.len());
            for i in 0..count {
                let scaled = (stereo_f32[i].clamp(-1.0, 1.0) * 32767.0).round();
                slot.pcm[i] = scaled.clamp(-32768.0, 32767.0) as i16;
            }
            for s in &mut slot.pcm[count..] {
                *s = 0;
            }

            let byte_len = (slot.pcm.len() * size_of::<i16>()) as u32;
            let data_ptr = slot.pcm.as_mut_ptr() as *mut u8;

            // SAFETY: 槽位当前不在飞（未交由驱动访问），写入稳定堆内存地址后按 WinMM 契约
            // 先 waveOutPrepareHeader 再 waveOutWrite。
            unsafe {
                (*slot.hdr).lp_data = data_ptr;
                (*slot.hdr).dw_buffer_length = byte_len;
                (*slot.hdr).dw_bytes_recorded = 0;
                (*slot.hdr).dw_user = slot_idx;
                (*slot.hdr).dw_flags = 0;
                (*slot.hdr).dw_loops = 0;
                (*slot.hdr).lp_next = ptr::null_mut();
                (*slot.hdr).reserved = 0;

                let prep =
                    waveOutPrepareHeader(self.handle, slot.hdr, size_of::<WaveHdr>() as u32);
                if prep != MMSYSERR_NOERROR {
                    return false;
                }
                slot.prepared = true;

                let wr = waveOutWrite(self.handle, slot.hdr, size_of::<WaveHdr>() as u32);
                if wr != MMSYSERR_NOERROR {
                    let _ =
                        waveOutUnprepareHeader(self.handle, slot.hdr, size_of::<WaveHdr>() as u32);
                    slot.prepared = false;
                    return false;
                }
            }

            slot.in_flight = true;
            true
        }
    }

    impl Drop for WinMmOutput {
        fn drop(&mut self) {
            // SAFETY: 先 waveOutReset 强制归还全部在飞缓冲，再逐个 unprepare，
            // 最后关闭设备句柄并释放堆上的 WaveHdr。
            unsafe {
                let _ = waveOutReset(self.handle);
                for slot in &mut self.slots {
                    let flags = ptr::read_volatile(addr_of!((*slot.hdr).dw_flags));
                    if slot.prepared || (flags & WHDR_PREPARED) != 0 {
                        let _ = waveOutUnprepareHeader(
                            self.handle,
                            slot.hdr,
                            size_of::<WaveHdr>() as u32,
                        );
                        slot.prepared = false;
                    }
                    slot.in_flight = false;
                }
                let _ = waveOutClose(self.handle);
                for slot in &mut self.slots {
                    if !slot.hdr.is_null() {
                        drop(Box::from_raw(slot.hdr));
                        slot.hdr = ptr::null_mut();
                    }
                }
            }
        }
    }
}

// ─────────────────────────────── 后台混音主循环 ───────────────────────────────

fn audio_worker_loop(shared: Arc<SharedState>) {
    let mut render_buf = vec![0.0_f32; BLOCK_FRAMES * (CHANNELS as usize)];

    #[cfg(windows)]
    let mut winmm = winmm_backend::WinMmOutput::try_open();
    #[cfg(windows)]
    let device_ready = winmm.is_some();

    #[cfg(not(windows))]
    let device_ready = false;

    shared
        .atomics
        .device_ready
        .store(device_ready, Ordering::Release);

    #[cfg(windows)]
    if let Some(output) = winmm.as_mut() {
        run_winmm_loop(&shared, output, &mut render_buf);
        // 如果硬件在运行中失效且尚未退出，无缝切换为静默虚拟时钟混音
        if !shared.atomics.shutdown.load(Ordering::Acquire) {
            shared.atomics.device_ready.store(false, Ordering::Release);
            drop(winmm);
            run_silent_clock_loop(&shared, &mut render_buf);
        }
        return;
    }

    run_silent_clock_loop(&shared, &mut render_buf);
}

#[cfg(windows)]
fn run_winmm_loop(
    shared: &SharedState,
    output: &mut winmm_backend::WinMmOutput,
    render_buf: &mut [f32],
) {
    let mut silent_blocks: u32 = IDLE_SILENCE_BLOCKS;

    while !shared.atomics.shutdown.load(Ordering::Acquire) {
        let in_flight = output.reclaim_completed();

        let should_produce = {
            let Ok(mixer) = shared.mixer.lock() else {
                break;
            };
            mixer.has_active_sources() || !mixer.meter_is_silent()
        };

        if should_produce {
            silent_blocks = 0;
        } else {
            silent_blocks = silent_blocks.saturating_add(1);
        }

        // 空载静音且全部已提交缓冲均已播完归还时，进入 Condvar 低功耗休眠
        if !should_produce && silent_blocks >= IDLE_SILENCE_BLOCKS && in_flight == 0 {
            shared.wait_for_activity(Duration::from_millis(25));
            continue;
        }

        // 4 块环形槽位轮转，维持最多 3 块并发在飞（约 42-64ms 响应延迟兼顾抗抖动不爆音）
        const MAX_IN_FLIGHT: usize = 3;
        let mut queued = in_flight;
        let mut submitted_any = false;
        while queued < MAX_IN_FLIGHT
            && let Some(slot_idx) = output.next_free_slot()
        {
            if !should_produce && silent_blocks >= IDLE_SILENCE_BLOCKS {
                break;
            }
            let still_active = render_and_publish(shared, render_buf);
            if !output.submit_block(slot_idx, render_buf) {
                return;
            }
            queued += 1;
            submitted_any = true;
            if still_active {
                silent_blocks = 0;
            } else {
                silent_blocks = silent_blocks.saturating_add(1);
                if silent_blocks >= IDLE_SILENCE_BLOCKS {
                    break;
                }
            }
        }

        if !submitted_any {
            thread::sleep(Duration::from_millis(4));
        }
    }
}

/// 无声卡环境或非 Windows 平台的虚拟实时时钟混音循环：
/// 按 1024 帧 / 48000 Hz（≈21.333ms）节拍精准推进音频流与电平表，空载时低功耗休眠。
fn run_silent_clock_loop(shared: &SharedState, render_buf: &mut [f32]) {
    let block_duration = Duration::from_nanos(
        ((BLOCK_FRAMES as u64) * 1_000_000_000) / (SAMPLE_RATE as u64),
    );
    let mut next_tick = Instant::now();
    let mut silent_blocks: u32 = IDLE_SILENCE_BLOCKS;

    while !shared.atomics.shutdown.load(Ordering::Acquire) {
        let should_produce = {
            let Ok(mixer) = shared.mixer.lock() else {
                break;
            };
            mixer.has_active_sources() || !mixer.meter_is_silent()
        };

        if !should_produce && silent_blocks >= IDLE_SILENCE_BLOCKS {
            shared.wait_for_activity(Duration::from_millis(25));
            next_tick = Instant::now();
            continue;
        }

        let still_active = render_and_publish(shared, render_buf);
        if still_active {
            silent_blocks = 0;
        } else {
            silent_blocks = silent_blocks.saturating_add(1);
        }

        next_tick += block_duration;
        let now = Instant::now();
        if let Some(wait) = next_tick.checked_duration_since(now) {
            shared.wait_for_activity(wait.min(Duration::from_millis(25)));
        } else {
            // 防止系统休眠恢复后追赶过多块
            next_tick = now;
        }
    }
}

fn render_and_publish(shared: &SharedState, render_buf: &mut [f32]) -> bool {
    let Ok(mut mixer) = shared.mixer.lock() else {
        return false;
    };
    let still_active = mixer.render_block(render_buf);
    shared.atomics.publish_meter(mixer.meter);
    shared
        .atomics
        .publish_clip_state(mixer.is_clip_playing(), mixer.clip_position_ms());
    still_active
}

// ─────────────────────────────── 公开引擎句柄 ───────────────────────────────

/// 线程安全、零第三方依赖的桌面端实时音频回放与即时合成试听引擎。
pub struct NativeAudioEngine {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl Default for NativeAudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeAudioEngine {
    /// 初始化引擎并启动独立低延迟后台混音线程 `studio-audio-engine`。
    /// 若本机无可用音频输出设备，自动降级为静默虚拟时钟混音模式，绝不 panic。
    pub fn new() -> Self {
        let shared = Arc::new(SharedState::new());
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("studio-audio-engine".to_string())
            .spawn(move || audio_worker_loop(worker_shared))
            .ok();

        Self { shared, worker }
    }

    /// 触发单个即时合成音符（供钢琴卷帘点键、画音符试听等场景低延迟发声）。
    pub fn trigger_note(
        &self,
        instrument: AudioSynthInstrument,
        pitch: u8,
        velocity: u8,
        duration_ms: u32,
        pan: f32,
    ) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.trigger_note(instrument, pitch, velocity, duration_ms, pan);
            self.shared.atomics.publish_meter(mixer.meter);
        }
        self.shared.notify_worker();
    }

    /// 同时触发一组和弦音符，自动按音高轻微铺开立体声像以获得宽广清晰的听感。
    pub fn trigger_chord(
        &self,
        instrument: AudioSynthInstrument,
        pitches: &[u8],
        velocity: u8,
        duration_ms: u32,
    ) {
        if pitches.is_empty() {
            return;
        }
        let count = pitches.len();
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            for (idx, &pitch) in pitches.iter().enumerate() {
                let pan = if count <= 1 {
                    0.0
                } else {
                    let t = (idx as f32) / ((count - 1) as f32);
                    (t * 2.0 - 1.0) * 0.35
                };
                mixer.trigger_note(instrument, pitch, velocity, duration_ms, pan);
            }
            self.shared.atomics.publish_meter(mixer.meter);
        }
        self.shared.notify_worker();
    }

    /// 解码 WAV 字节流并按 `clip_key` 缓存进引擎，返回音频总时长（毫秒）。
    pub fn load_clip_wav(&self, clip_key: &str, wav_bytes: &[u8]) -> Result<u64, String> {
        let buffer = decode_wav_pcm(wav_bytes)?;
        Ok(self.load_clip_buffer(clip_key, buffer))
    }

    /// 直接装载已解码好的 `AudioBuffer`，返回音频总时长（毫秒）。
    pub fn load_clip_buffer(&self, clip_key: &str, buffer: AudioBuffer) -> u64 {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.load_clip_buffer(clip_key, buffer)
        } else {
            0
        }
    }

    /// 检查指定 `clip_key` 是否已装载在缓存中。
    pub fn has_clip(&self, clip_key: &str) -> bool {
        self.shared
            .mixer
            .lock()
            .is_ok_and(|mixer| mixer.has_clip(clip_key))
    }

    /// 从缓存中移除指定 `clip_key`（若该音轨正在播放，已持有的 `Arc` 仍安全播放直到停止）。
    pub fn unload_clip(&self, clip_key: &str) -> bool {
        self.shared
            .mixer
            .lock()
            .is_ok_and(|mut mixer| mixer.unload_clip(clip_key))
    }

    /// 从 `start_ms` 起播放已缓存的音轨，支持音量调节与可选区间循环 `loop_range_ms`。
    pub fn play_clip(
        &self,
        clip_key: &str,
        start_ms: u64,
        volume: f32,
        loop_range_ms: Option<(u64, u64)>,
    ) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.play_clip(clip_key, start_ms, volume, loop_range_ms);
            self.shared
                .atomics
                .publish_clip_state(mixer.is_clip_playing(), mixer.clip_position_ms());
        }
        self.shared.notify_worker();
    }

    /// 将当前音轨播放头精确跳转到 `position_ms`。
    pub fn seek_clip(&self, position_ms: u64) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.seek_clip(position_ms);
            self.shared
                .atomics
                .publish_clip_state(mixer.is_clip_playing(), mixer.clip_position_ms());
        }
        self.shared.notify_worker();
    }

    /// 实时调整当前播放音轨的增益（钳位在 `[0.0, 2.0]`）。
    pub fn set_clip_volume(&self, volume: f32) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.set_clip_volume(volume);
        }
    }

    /// 停止当前音轨回放（保留当前位置便于恢复或查询）。
    pub fn stop_clip(&self) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.stop_clip();
            self.shared
                .atomics
                .publish_clip_state(mixer.is_clip_playing(), mixer.clip_position_ms());
        }
    }

    /// 立即停止所有合成器复音与音轨回放（Panic / All Notes Off）。
    pub fn stop_all(&self) {
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.stop_all();
            self.shared.atomics.publish_meter(mixer.meter);
            self.shared
                .atomics
                .publish_clip_state(mixer.is_clip_playing(), mixer.clip_position_ms());
        }
    }

    /// 无锁查询当前音轨播放头位置（毫秒）；未加载/未选择音轨时返回 `None`。
    pub fn clip_position_ms(&self) -> Option<u64> {
        let raw = self.shared.atomics.clip_pos_ms.load(Ordering::Relaxed);
        if raw == NO_CLIP_POS_SENTINEL {
            None
        } else {
            Some(raw)
        }
    }

    /// 无锁查询当前是否有音轨正在回放。
    pub fn is_clip_playing(&self) -> bool {
        self.shared.atomics.clip_playing.load(Ordering::Relaxed)
    }

    /// 无锁读取实时立体声 VU 电平表与设备就绪状态快照。
    pub fn meter(&self) -> AudioMeter {
        self.shared.atomics.snapshot_meter()
    }

    /// 设置主总线输出音量（钳位在 `[0.0, 2.0]`）。
    pub fn set_master_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            DEFAULT_MASTER_VOLUME
        };
        self.shared
            .atomics
            .master_volume_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
        if let Ok(mut mixer) = self.shared.mixer.lock() {
            mixer.set_master_volume(clamped);
        }
    }

    /// 无锁查询当前主总线音量。
    pub fn master_volume(&self) -> f32 {
        f32::from_bits(self.shared.atomics.master_volume_bits.load(Ordering::Relaxed))
    }
}

impl Drop for NativeAudioEngine {
    fn drop(&mut self) {
        self.shared.atomics.shutdown.store(true, Ordering::Release);
        self.shared.notify_worker();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn build_wav_bytes(
        format_tag: u16,
        channels: u16,
        sample_rate: u32,
        bits_per_sample: u16,
        data: &[u8],
        extra_chunks_before_fmt: &[(&[u8; 4], &[u8])],
        extra_chunks_before_data: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");

        for (id, payload) in extra_chunks_before_fmt {
            push_chunk(&mut body, id, payload);
        }

        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let mut fmt = Vec::with_capacity(16);
        fmt.extend_from_slice(&format_tag.to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&sample_rate.to_le_bytes());
        fmt.extend_from_slice(&byte_rate.to_le_bytes());
        fmt.extend_from_slice(&block_align.to_le_bytes());
        fmt.extend_from_slice(&bits_per_sample.to_le_bytes());
        push_chunk(&mut body, b"fmt ", &fmt);

        for (id, payload) in extra_chunks_before_data {
            push_chunk(&mut body, id, payload);
        }

        push_chunk(&mut body, b"data", data);

        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn push_chunk(buf: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        buf.extend_from_slice(id);
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(payload);
        if (payload.len() & 1) == 1 {
            buf.push(0);
        }
    }

    #[test]
    fn wav_decode_16bit_mono_and_stereo_exact() {
        // 16-bit mono @ 48kHz
        let mono_pcm: Vec<i16> = vec![0, 16384, -16384, 32767, -32768];
        let mut mono_bytes = Vec::new();
        for s in &mono_pcm {
            mono_bytes.extend_from_slice(&s.to_le_bytes());
        }
        let wav_mono = build_wav_bytes(1, 1, 48_000, 16, &mono_bytes, &[], &[]);
        let decoded = decode_wav_pcm(&wav_mono).expect("mono 16-bit wav should decode");
        assert_eq!(decoded.sample_rate, SAMPLE_RATE);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.frame_count(), mono_pcm.len());
        assert!(!decoded.is_empty());
        assert!((decoded.samples[2] - 0.5).abs() < 1e-4);
        assert!((decoded.samples[3] - 0.5).abs() < 1e-4);
        assert!((decoded.samples[4] + 0.5).abs() < 1e-4);
        assert!((decoded.samples[5] + 0.5).abs() < 1e-4);

        // 16-bit stereo @ 48kHz（480 帧 = 10ms）
        let frames = 480usize;
        let mut stereo_bytes = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let l: i16 = if i % 2 == 0 { 16384 } else { -16384 };
            let r: i16 = 8192;
            stereo_bytes.extend_from_slice(&l.to_le_bytes());
            stereo_bytes.extend_from_slice(&r.to_le_bytes());
        }
        let wav_stereo = build_wav_bytes(1, 2, 48_000, 16, &stereo_bytes, &[], &[]);
        let decoded_st = decode_wav_pcm(&wav_stereo).expect("stereo 16-bit wav should decode");
        assert_eq!(decoded_st.frame_count(), frames);
        assert_eq!(decoded_st.duration_ms, 10);
        assert!((decoded_st.samples[0] - 0.5).abs() < 1e-4);
        assert!((decoded_st.samples[1] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn wav_decode_resamples_44100_to_48000() {
        let src_rate = 44_100u32;
        let src_frames = 4410usize; // 精确 100ms
        let freq = 440.0_f32;
        let mut pcm_bytes = Vec::with_capacity(src_frames * 4);
        for i in 0..src_frames {
            let t = (i as f32) / (src_rate as f32);
            let l = ((TAU * freq * t).sin() * 24000.0) as i16;
            let r = ((TAU * freq * t).cos() * 24000.0) as i16;
            pcm_bytes.extend_from_slice(&l.to_le_bytes());
            pcm_bytes.extend_from_slice(&r.to_le_bytes());
        }

        let wav = build_wav_bytes(1, 2, src_rate, 16, &pcm_bytes, &[], &[]);
        let decoded = decode_wav_pcm(&wav).expect("44.1kHz wav should resample cleanly");
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.frame_count(), 4800);
        assert_eq!(decoded.duration_ms, 100);
        assert!(decoded.samples.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));

        // 用正弦过零次数校验重采样后频率保持在 440Hz（100ms 应有 ~44 个正向过零）
        let mut pos_crossings = 0usize;
        for f in 1..decoded.frame_count() {
            let prev = decoded.samples[(f - 1) * 2];
            let curr = decoded.samples[f * 2];
            if prev <= 0.0 && curr > 0.0 {
                pos_crossings += 1;
            }
        }
        assert!(
            (42..=46).contains(&pos_crossings),
            "expected ~44 positive crossings for 440Hz/100ms, got {pos_crossings}"
        );
    }

    #[test]
    fn wav_decode_8bit_pcm_and_32bit_float_with_22050_resample() {
        // 8-bit unsigned PCM @ 22050Hz mono
        let u8_data = vec![128u8, 255, 0, 192, 64, 128, 255, 0];
        let wav_u8 = build_wav_bytes(1, 1, 22_050, 8, &u8_data, &[], &[]);
        let decoded_u8 = decode_wav_pcm(&wav_u8).expect("8-bit PCM wav should decode");
        assert_eq!(decoded_u8.sample_rate, 48_000);
        assert!(decoded_u8.frame_count() >= 16);
        assert!(decoded_u8.samples.iter().all(|s| (-1.0..=1.0).contains(s)));

        // 32-bit IEEE float @ 48000Hz stereo（包含超幅与 NaN 容错）
        let float_vals: [f32; 6] = [0.5, -0.5, 2.5, -3.0, f32::NAN, 0.25];
        let mut f_bytes = Vec::new();
        for v in float_vals {
            f_bytes.extend_from_slice(&v.to_le_bytes());
        }
        let wav_f32 = build_wav_bytes(3, 2, 48_000, 32, &f_bytes, &[], &[]);
        let decoded_f32 = decode_wav_pcm(&wav_f32).expect("32-bit float wav should decode");
        assert_eq!(decoded_f32.frame_count(), 3);
        assert!((decoded_f32.samples[0] - 0.5).abs() < 1e-6);
        assert!((decoded_f32.samples[2] - 1.0).abs() < 1e-6);
        assert!((decoded_f32.samples[3] + 1.0).abs() < 1e-6);
        assert_eq!(decoded_f32.samples[4], 0.0);
        assert!((decoded_f32.samples[5] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn wav_decode_skips_junk_list_and_fact_chunks() {
        let mut pcm_bytes = Vec::new();
        for s in [10000i16, -10000, 20000, -20000] {
            pcm_bytes.extend_from_slice(&s.to_le_bytes());
        }
        // 故意包含奇数长度 JUNK（5 字节）检验 RIFF 偶字节填充处理
        let wav = build_wav_bytes(
            1,
            2,
            48_000,
            16,
            &pcm_bytes,
            &[(b"JUNK", b"abcde")],
            &[(b"fact", &[2, 0, 0, 0]), (b"LIST", b"INFOICMTtest123")],
        );

        let decoded = decode_wav_pcm(&wav).expect("WAV with JUNK/fact/LIST should decode");
        assert_eq!(decoded.frame_count(), 2);
        assert!((decoded.samples[0] - (10000.0 / 32768.0)).abs() < 1e-4);
        assert!((decoded.samples[2] - (20000.0 / 32768.0)).abs() < 1e-4);
    }

    #[test]
    fn wav_decode_rejects_corrupted_headers() {
        assert!(decode_wav_pcm(&[]).is_err());
        assert!(decode_wav_pcm(b"NOT_A_WAV_FILE").is_err());
        assert!(decode_wav_pcm(b"RIFF\x20\x00\x00\x00AVI ").is_err());

        // 缺少 data chunk
        let mut no_data = Vec::new();
        no_data.extend_from_slice(b"RIFF");
        no_data.extend_from_slice(&28u32.to_le_bytes());
        no_data.extend_from_slice(b"WAVE");
        push_chunk(
            &mut no_data,
            b"fmt ",
            &[1, 0, 2, 0, 0x80, 0xBB, 0, 0, 0, 0xEE, 2, 0, 4, 0, 16, 0],
        );
        assert!(decode_wav_pcm(&no_data).is_err());

        // 不支持的编码格式（如 ADPCM tag = 2）
        let bad_fmt = build_wav_bytes(2, 2, 48_000, 16, &[0; 16], &[], &[]);
        assert!(decode_wav_pcm(&bad_fmt).is_err());

        // data chunk 声明长度超过实际文件字节
        let mut truncated = build_wav_bytes(1, 2, 48_000, 16, &[0; 32], &[], &[]);
        truncated.truncate(truncated.len() - 10);
        assert!(decode_wav_pcm(&truncated).is_err());
    }

    #[test]
    fn all_eight_synth_instruments_produce_bounded_nonzero_audio() {
        let mut buf = vec![0.0_f32; BLOCK_FRAMES * 2];

        for instrument in AudioSynthInstrument::ALL {
            let mut mixer = MixerCore::new();
            let pitches: &[u8] = if instrument == AudioSynthInstrument::DrumKit {
                &[36, 38, 42, 49, 45, 60]
            } else {
                &[60, 64, 67]
            };

            for &p in pitches {
                mixer.trigger_note(instrument, p, 120, 260, 0.0);
            }

            let mut max_abs = 0.0_f32;
            let mut energy = 0.0_f32;
            // 渲染 8 块（≈170ms），足以覆盖慢起音 Pad / Strings 的起音段
            for _ in 0..8 {
                mixer.render_block(&mut buf);
                for &s in &buf {
                    assert!(
                        s.is_finite() && (-1.0..=1.0).contains(&s),
                        "{instrument:?} produced out-of-range sample {s}"
                    );
                    max_abs = max_abs.max(s.abs());
                    energy += s * s;
                }
            }

            assert!(
                max_abs > 0.02 && energy > 1.0,
                "{instrument:?} produced near-silent audio: max_abs={max_abs}, energy={energy}"
            );
        }

        // 极限压力测试：32 复音全满 + 最大主音量，软限幅后必须严格保持在 [-1.0, 1.0]
        let mut stress = MixerCore::new();
        stress.set_master_volume(2.0);
        for i in 0..MAX_POLYPHONY {
            stress.trigger_note(
                AudioSynthInstrument::MoonlightPiano,
                48 + (i as u8 % 24),
                127,
                500,
                0.0,
            );
        }
        stress.render_block(&mut buf);
        assert!(buf.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));
    }

    #[test]
    fn instrument_slug_parsing_and_stereo_panning() {
        for inst in AudioSynthInstrument::ALL {
            assert_eq!(AudioSynthInstrument::from_slug(inst.slug()), inst);
            assert!(!inst.label().is_empty());
        }
        assert_eq!(
            AudioSynthInstrument::from_slug("Moonlight_Piano"),
            AudioSynthInstrument::MoonlightPiano
        );
        assert_eq!(
            AudioSynthInstrument::from_slug("electricPiano"),
            AudioSynthInstrument::ElectricPiano
        );
        assert_eq!(
            AudioSynthInstrument::from_slug("drums"),
            AudioSynthInstrument::DrumKit
        );
        assert_eq!(
            AudioSynthInstrument::from_slug("unknown-xyz"),
            AudioSynthInstrument::MoonlightPiano
        );

        // 验证左声像 pan=-1.0 时左声道有能量而右声道几乎为 0
        let mut mixer = MixerCore::new();
        mixer.trigger_note(AudioSynthInstrument::MoonlightPiano, 69, 110, 200, -1.0);
        let mut buf = vec![0.0_f32; BLOCK_FRAMES * 2];
        mixer.render_block(&mut buf);
        let l_energy: f32 = buf.iter().step_by(2).map(|x| x * x).sum();
        let r_energy: f32 = buf.iter().skip(1).step_by(2).map(|x| x * x).sum();
        assert!(l_energy > 0.5, "left channel should have energy");
        assert!(r_energy < 1e-6, "right channel should be silent at pan=-1.0");
    }

    #[test]
    fn audio_meter_rms_peak_accuracy_and_silence_decay() {
        let mut mixer = MixerCore::new();
        mixer.set_master_volume(1.0);

        // 构造 1 块恒定 DC 音轨：左 0.5、右 0.25（经 tanh 软限幅后理论值分别为 tanh(0.5) 与 tanh(0.25)）
        let frames = BLOCK_FRAMES;
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            samples.push(0.5);
            samples.push(0.25);
        }
        let clip = AudioBuffer {
            sample_rate: SAMPLE_RATE,
            channels: 2,
            samples,
            duration_ms: frames_to_ms(frames),
        };
        mixer.load_clip_buffer("dc_test", clip);
        mixer.play_clip("dc_test", 0, 1.0, None);

        let mut buf = vec![0.0_f32; frames * 2];
        mixer.render_block(&mut buf);

        let expected_l = 0.5_f32.tanh();
        let expected_r = 0.25_f32.tanh();
        assert!((mixer.meter.left_rms - expected_l).abs() < 1e-3);
        assert!((mixer.meter.right_rms - expected_r).abs() < 1e-3);
        assert!((mixer.meter.left_peak - expected_l).abs() < 1e-3);
        assert!((mixer.meter.right_peak - expected_r).abs() < 1e-3);

        // 音轨播完进入静音，验证平滑衰减直至完全归零
        assert!(!mixer.is_clip_playing());
        let prev_rms = mixer.meter.left_rms;
        mixer.render_block(&mut buf);
        assert!(mixer.meter.left_rms < prev_rms && mixer.meter.left_rms > 0.0);

        for _ in 0..60 {
            mixer.render_block(&mut buf);
        }
        assert_eq!(mixer.meter.left_rms, 0.0);
        assert_eq!(mixer.meter.right_rms, 0.0);
        assert_eq!(mixer.meter.left_peak, 0.0);
        assert_eq!(mixer.meter.right_peak, 0.0);
    }

    #[test]
    fn clip_playback_seek_volume_and_loop_wrap() {
        // 构造 100ms（4800 帧）渐变斜坡测试音轨，帧号 i 编码到左声道便于验证精准回绕
        let total_frames = 4800usize;
        let mut samples = Vec::with_capacity(total_frames * 2);
        for i in 0..total_frames {
            let v = ((i as f32) / (total_frames as f32)) * 0.5;
            samples.push(v);
            samples.push(-v);
        }
        let clip = AudioBuffer {
            sample_rate: SAMPLE_RATE,
            channels: 2,
            samples,
            duration_ms: 100,
        };

        let mut mixer = MixerCore::new();
        mixer.set_master_volume(1.0);
        let dur = mixer.load_clip_buffer("ramp", clip);
        assert_eq!(dur, 100);
        assert!(mixer.has_clip("ramp"));

        // 循环区间 [20ms, 50ms] => 帧 [960, 2400)，共 1440 帧
        mixer.play_clip("ramp", 40, 1.0, Some((20, 50)));
        assert!(mixer.is_clip_playing());
        assert_eq!(mixer.clip_position_ms(), Some(40));

        // 40ms = 1920 帧；推进 1024 帧：480 帧到达 2400 -> 回绕到 960 -> 再走 544 帧 = 1504 帧
        let mut buf = vec![0.0_f32; BLOCK_FRAMES * 2];
        mixer.render_block(&mut buf);
        assert!(mixer.is_clip_playing());
        let expected_ms = frames_to_ms(1504);
        assert_eq!(mixer.clip_position_ms(), Some(expected_ms));

        // 核验跨循环边界后第 480 帧精确取自帧 960（回绕起点）
        let expected_wrap_sample = ((960.0 / 4800.0) * 0.5_f32).tanh();
        assert!(
            (buf[480 * 2] - expected_wrap_sample).abs() < 1e-4,
            "wrap sample mismatch: got {}, expected {}",
            buf[480 * 2],
            expected_wrap_sample
        );

        // Seek + 音量归零校验
        mixer.seek_clip(25);
        assert_eq!(mixer.clip_position_ms(), Some(25));
        mixer.set_clip_volume(0.0);
        mixer.render_block(&mut buf);
        assert!(buf.iter().all(|&s| s == 0.0));

        // 取消循环后播到末尾自动停止
        mixer.play_clip("ramp", 90, 1.0, None);
        mixer.render_block(&mut buf);
        assert!(!mixer.is_clip_playing());
        assert_eq!(mixer.clip_position_ms(), Some(100));

        assert!(mixer.unload_clip("ramp"));
        assert!(!mixer.has_clip("ramp"));
    }

    #[test]
    fn voice_stealing_caps_polyphony_at_max() {
        let mut mixer = MixerCore::new();
        for i in 0..48u8 {
            mixer.trigger_note(
                AudioSynthInstrument::CelestaBox,
                40 + (i % 40),
                100,
                400,
                0.0,
            );
        }
        assert_eq!(mixer.count_active_voices(), MAX_POLYPHONY);

        let mut buf = vec![0.0_f32; BLOCK_FRAMES * 2];
        mixer.render_block(&mut buf);
        assert!(mixer.meter.active_voices <= MAX_POLYPHONY);

        mixer.stop_all();
        assert_eq!(mixer.count_active_voices(), 0);
    }

    #[test]
    fn engine_lifecycle_control_surface_is_safe_and_clean() {
        assert_eq!(SAMPLE_RATE, 48_000);
        assert_eq!(CHANNELS, 2);
        assert_eq!(BITS_PER_SAMPLE, 16);
        assert_eq!(RING_BUFFERS, 4);

        let engine = NativeAudioEngine::default();
        assert!((engine.master_volume() - DEFAULT_MASTER_VOLUME).abs() < 1e-6);

        engine.set_master_volume(0.75);
        assert!((engine.master_volume() - 0.75).abs() < 1e-6);

        // 准备一段 60ms 16-bit WAV
        let frames = 2880usize;
        let mut pcm = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let v = (((i as f32) * 0.08).sin() * 12000.0) as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        let wav = build_wav_bytes(1, 2, 48_000, 16, &pcm, &[], &[]);

        let dur = engine
            .load_clip_wav("preview_a1", &wav)
            .expect("valid wav should load");
        assert_eq!(dur, 60);
        assert!(engine.has_clip("preview_a1"));

        engine.trigger_note(AudioSynthInstrument::MoonlightPiano, 60, 100, 120, -0.2);
        engine.trigger_chord(AudioSynthInstrument::WarmPad, &[60, 64, 67], 90, 150);
        engine.play_clip("preview_a1", 10, 0.8, Some((0, 60)));
        assert!(engine.is_clip_playing());
        assert_eq!(engine.clip_position_ms(), Some(10));

        engine.seek_clip(25);
        assert_eq!(engine.clip_position_ms(), Some(25));
        engine.set_clip_volume(0.5);

        // 等待后台线程渲染至少 1~2 块以验证真实电平表更新与不崩溃
        thread::sleep(Duration::from_millis(60));
        let meter = engine.meter();
        assert!(meter.left_rms.is_finite() && (0.0..=1.0).contains(&meter.left_rms));
        assert!(meter.right_peak.is_finite() && (0.0..=1.0).contains(&meter.right_peak));

        engine.stop_clip();
        assert!(!engine.is_clip_playing());
        engine.stop_all();
        assert!(engine.unload_clip("preview_a1"));
        assert!(!engine.has_clip("preview_a1"));
        // Drop 在此处自动执行，验证后台线程干净退出不卡死
    }

    #[cfg(windows)]
    #[test]
    fn winmm_struct_layout_matches_windows_abi() {
        use std::mem::{offset_of, size_of};
        use winmm_backend::{WaveFormatEx, WaveHdr};

        assert_eq!(offset_of!(WaveFormatEx, cb_size), 16);
        assert!(size_of::<WaveFormatEx>() >= 18);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(size_of::<WaveHdr>(), 48);
            assert_eq!(offset_of!(WaveHdr, dw_flags), 24);
        } else {
            assert_eq!(size_of::<WaveHdr>(), 32);
            assert_eq!(offset_of!(WaveHdr, dw_flags), 16);
        }
    }
}
