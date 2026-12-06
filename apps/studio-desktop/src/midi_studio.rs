//! 月光液态玻璃风格 60fps 专业 MIDI 钢琴卷帘编曲工坊模块。
//!
//! 采用与 `video_studio.rs` 一致的完全解耦架构：
//! - 外部只读上下文 [`MidiStudioContext`] 注入工程列表、模板列表、视频工程目标、音频播放状态与立体声 VU 电平；
//! - 持久化前端交互状态 [`MidiStudioState`] 管理本地 60fps 乐观编辑缓冲、卷帘滚动缩放、拖拽态与快捷键提示；
//! - 纯输出动作枚举 [`MidiStudioAction`] 向宿主 `app.rs` 回传网络请求、实时试听发声、播放控制与跨工坊导出动作。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Margin, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, pos2, vec2,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::theme;

// ─────────────────────────────── 常量与月光轨道色板 ───────────────────────────────

/// 标准 MIDI 每四分音符 Tick 数（可整除 2、3、4、6、8、12、16）。
pub const MIDI_PPQ: u32 = 480;

/// 钢琴卷帘可见音域范围（C1 = 24 至 C8 = 108，完整覆盖 7 个八度与 GM 打击乐映射）。
pub const PIANO_MIN_PITCH: u8 = 24;
pub const PIANO_MAX_PITCH: u8 = 108;

/// 左侧多轨轨道面板固定宽度。
const TRACK_SIDEBAR_WIDTH: f32 = 240.0;
/// 钢琴键盘竖列固定宽度。
const PIANO_KEY_WIDTH: f32 = 62.0;
/// 顶部时间标尺高度。
const RULER_HEIGHT: f32 = 28.0;
/// 底部力度编辑条高度。
const VELOCITY_LANE_HEIGHT: f32 = 76.0;
/// 音符右边缘时值拉伸热区宽度。
const NOTE_RESIZE_EDGE_PX: f32 = 7.0;

/// 十二平均律音名表（半音 0..=11）。
pub const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// 月光主题多轨高辨识度色板。
pub const TRACK_PALETTE: [&str; 8] = [
    "#8EA6FF", // 月影长春花蓝
    "#C09CFF", // 薰衣草紫
    "#6EE0BE", // 碧月薄荷青
    "#F5B971", // 暖月琥珀金
    "#F48FB1", // 星霞柔粉
    "#7CC6FE", // 晴空冰蓝
    "#A5B4FC", // 银灰靛紫
    "#FF9E80", // 晚霞珊瑚橙
];

// ─────────────────────────────── 音色、调式与量化模型 ───────────────────────────────

/// 内置 8 种月光合成器音色类型（与后端 `MidiInstrument` 协议严格对齐）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiInstrumentKind {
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

impl MidiInstrumentKind {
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

    pub const fn slug(self) -> &'static str {
        match self {
            Self::MoonlightPiano => "moonlight_piano",
            Self::CelestaBox => "celesta_box",
            Self::WarmPad => "warm_pad",
            Self::ElectricPiano => "electric_piano",
            Self::PluckHarp => "pluck_harp",
            Self::SynthBass => "synth_bass",
            Self::StringEnsemble => "string_ensemble",
            Self::DrumKit => "drum_kit",
        }
    }

    pub fn from_slug(raw: &str) -> Self {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "moonlight_piano" | "moonlightpiano" | "piano" => Self::MoonlightPiano,
            "celesta_box" | "celestabox" | "celesta" | "music_box" => Self::CelestaBox,
            "warm_pad" | "warmpad" | "pad" => Self::WarmPad,
            "electric_piano" | "electricpiano" | "epiano" => Self::ElectricPiano,
            "pluck_harp" | "pluckharp" | "harp" => Self::PluckHarp,
            "synth_bass" | "synthbass" | "bass" => Self::SynthBass,
            "string_ensemble" | "stringensemble" | "strings" => Self::StringEnsemble,
            "drum_kit" | "drumkit" | "drums" | "drum" => Self::DrumKit,
            _ => Self::MoonlightPiano,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::MoonlightPiano => "月影钢琴",
            Self::CelestaBox => "月光八音盒",
            Self::WarmPad => "星云铺底",
            Self::ElectricPiano => "柔电钢",
            Self::PluckHarp => "星辰竖琴",
            Self::SynthBass => "深潜贝斯",
            Self::StringEnsemble => "弦乐合奏",
            Self::DrumKit => "电子鼓组",
        }
    }

    pub const fn is_drum(self) -> bool {
        matches!(self, Self::DrumKit)
    }

    /// 新增轨道时按音色给出默认试听参考音高。
    pub const fn audition_pitch(self) -> u8 {
        match self {
            Self::SynthBass => 45, // A2
            Self::DrumKit => 36,   // 底鼓 Kick
            Self::CelestaBox => 72, // C5
            _ => 60,               // C4
        }
    }
}

/// 6 种作曲调式音阶，用于高亮卷帘调内音阶行并辅助不跑调创作。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiScaleKind {
    #[default]
    Chromatic,
    Major,
    Minor,
    Lydian,
    PentatonicMajor,
    PentatonicMinor,
}

impl MidiScaleKind {
    pub const ALL: [Self; 6] = [
        Self::Chromatic,
        Self::Major,
        Self::Minor,
        Self::Lydian,
        Self::PentatonicMajor,
        Self::PentatonicMinor,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Chromatic => "chromatic",
            Self::Major => "major",
            Self::Minor => "minor",
            Self::Lydian => "lydian",
            Self::PentatonicMajor => "pentatonic_major",
            Self::PentatonicMinor => "pentatonic_minor",
        }
    }

    pub fn from_slug(raw: &str) -> Self {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "chromatic" => Self::Chromatic,
            "major" | "ionian" => Self::Major,
            "minor" | "natural_minor" | "aeolian" => Self::Minor,
            "lydian" => Self::Lydian,
            "pentatonic_major" | "pentatonicmajor" | "major_pentatonic" => Self::PentatonicMajor,
            "pentatonic_minor" | "pentatonicminor" | "minor_pentatonic" => Self::PentatonicMinor,
            _ => Self::Chromatic,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Chromatic => "半音自由",
            Self::Major => "大调",
            Self::Minor => "自然小调",
            Self::Lydian => "梦幻 Lydian",
            Self::PentatonicMajor => "五声大调",
            Self::PentatonicMinor => "五声小调",
        }
    }
}

/// 判断给定 MIDI 音高（`0..=127`）是否位于指定根音（`0..=11`，C=0）与调式音阶之内。
pub fn is_in_scale(pitch: u8, root: u8, scale: MidiScaleKind) -> bool {
    let degree = ((pitch % 12) + 12 - (root % 12)) % 12;
    match scale {
        MidiScaleKind::Chromatic => true,
        MidiScaleKind::Major => matches!(degree, 0 | 2 | 4 | 5 | 7 | 9 | 11),
        MidiScaleKind::Minor => matches!(degree, 0 | 2 | 3 | 5 | 7 | 8 | 10),
        MidiScaleKind::Lydian => matches!(degree, 0 | 2 | 4 | 6 | 7 | 9 | 11),
        MidiScaleKind::PentatonicMajor => matches!(degree, 0 | 2 | 4 | 7 | 9),
        MidiScaleKind::PentatonicMinor => matches!(degree, 0 | 3 | 5 | 7 | 10),
    }
}

/// 将任意 MIDI 音高吸附到最近的调内音高（距离相同时优先向低半音回落，避免意外跳高）。
pub fn snap_pitch_to_scale(pitch: u8, root: u8, scale: MidiScaleKind) -> u8 {
    let clamped = pitch.min(127);
    if is_in_scale(clamped, root, scale) {
        return clamped;
    }
    for offset in 1..=6u8 {
        if let Some(low) = clamped.checked_sub(offset) {
            if is_in_scale(low, root, scale) {
                return low;
            }
        }
        let high = clamped.saturating_add(offset).min(127);
        if is_in_scale(high, root, scale) {
            return high;
        }
    }
    clamped
}

/// 钢琴卷帘量化网格精度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QuantizeGrid {
    Quarter,
    #[default]
    Eighth,
    Sixteenth,
    EighthTriplet,
}

impl QuantizeGrid {
    pub const ALL: [Self; 4] = [
        Self::Quarter,
        Self::Eighth,
        Self::Sixteenth,
        Self::EighthTriplet,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Quarter => "1/4 拍",
            Self::Eighth => "1/8 拍",
            Self::Sixteenth => "1/16 拍",
            Self::EighthTriplet => "1/8 三连音",
        }
    }

    pub const fn ticks(self, ppq: u32) -> u32 {
        let base = if ppq < 24 { MIDI_PPQ } else { ppq };
        match self {
            Self::Quarter => base,
            Self::Eighth => base / 2,
            Self::Sixteenth => base / 4,
            Self::EighthTriplet => base / 3,
        }
    }
}

// ─────────────────────────────── 视图模型 ───────────────────────────────

/// 单个 MIDI 音符视图模型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiNoteView {
    pub id: String,
    pub pitch: u8,
    pub start_tick: u32,
    pub duration_tick: u32,
    pub velocity: u8,
}

/// 单条 MIDI 轨道视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct MidiTrackView {
    pub id: String,
    pub name: String,
    pub instrument: MidiInstrumentKind,
    pub color: String,
    pub volume: f32,
    pub pan: f32,
    pub muted: bool,
    pub solo: bool,
    pub notes: Vec<MidiNoteView>,
}

/// 完整 MIDI 工程视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct MidiProjectView {
    pub id: String,
    pub name: String,
    pub updated_at: String,
    pub bpm: f32,
    pub ppq: u32,
    pub time_sig_num: u8,
    pub time_sig_den: u8,
    pub scale_root: u8,
    pub scale_kind: MidiScaleKind,
    pub loop_enabled: bool,
    pub loop_start_tick: u32,
    pub loop_end_tick: u32,
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_count: usize,
    pub redo_count: usize,
    pub tracks: Vec<MidiTrackView>,
}

/// 原创 MIDI 作曲模板视图模型。
#[derive(Clone, Debug, PartialEq)]
pub struct MidiTemplateView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub bpm: f32,
    pub scale_label: String,
    pub time_sig_num: u8,
    pub time_sig_den: u8,
    pub scale_root: u8,
    pub scale_kind: MidiScaleKind,
    pub track_count: usize,
    pub duration_ms: u64,
}

/// 目标视频工程下拉项（用于「送入视频 A1 轨」跨工坊联动）。
#[derive(Clone, Copy, Debug)]
pub struct MidiVideoTarget<'a> {
    pub id: &'a str,
    pub name: &'a str,
}

/// 绘制 MIDI 编曲工坊所需的外部只读上下文。
#[derive(Default)]
pub struct MidiStudioContext<'a> {
    pub projects: &'a [MidiProjectView],
    pub selected_project_id: Option<&'a str>,
    pub templates: &'a [MidiTemplateView],
    pub video_targets: &'a [MidiVideoTarget<'a>],
    pub is_playing: bool,
    pub playback_ms: u64,
    pub is_rendering: bool,
    pub meter_left: f32,
    pub meter_right: f32,
    pub status_banner: Option<&'a str>,
}

/// MIDI 编曲工坊向宿主 `app.rs` 回传的全部动作。
#[derive(Clone, Debug)]
pub enum MidiStudioAction {
    RefreshProjects,
    CreateProject {
        name: String,
        bpm: f32,
        template_id: Option<String>,
    },
    SelectProject {
        id: String,
    },
    DeleteProject {
        id: String,
    },
    SaveProject {
        project_id: String,
        payload: Value,
    },
    UndoProject {
        project_id: String,
    },
    RedoProject {
        project_id: String,
    },
    PreviewNote {
        instrument: String,
        pitch: u8,
        velocity: u8,
        duration_ms: u32,
        pan: f32,
    },
    RenderAndPlay {
        project_id: String,
        start_ms: u64,
        loop_range_ms: Option<(u64, u64)>,
    },
    StopPlayback,
    ExportMid {
        project_id: String,
        destination: PathBuf,
    },
    ImportMid {
        file: PathBuf,
    },
    SendToVideo {
        midi_project_id: String,
        video_project_id: String,
        start_ms: u64,
        volume: f32,
    },
}

// ─────────────────────────────── 钢琴卷帘拖拽与前端持久化状态 ───────────────────────────────

#[derive(Clone, Debug)]
enum RollDrag {
    DrawNote {
        note_id: String,
        anchor_tick: u32,
    },
    MoveNote {
        note_id: String,
        orig_start_tick: u32,
        orig_pitch: u8,
        grab_offset_ticks: i64,
        last_preview_pitch: u8,
        moved: bool,
    },
    ResizeNote {
        note_id: String,
        orig_duration_tick: u32,
        changed: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopHandleDrag {
    Start,
    End,
}

/// 月光 MIDI 编曲工坊持久化前端状态。
#[derive(Clone, Debug)]
pub struct MidiStudioState {
    pub active_track_id: Option<String>,
    pub selected_note_id: Option<String>,
    pub quantize: QuantizeGrid,
    pub snap_to_scale: bool,
    pub playhead_ms: u64,
    pub scroll_x_ticks: f32,
    pub scroll_y_px: f32,
    pub pixels_per_beat: f32,
    pub row_height: f32,
    pub new_project_name: String,
    pub selected_video_target_id: String,
    pub send_to_video_start_ms: u64,
    pub send_to_video_volume: f32,
    pub show_send_options: bool,
    pub confirm_delete_project_id: Option<String>,
    pub notice: Option<(String, f64)>,

    // 本地 60fps 乐观编辑镜像（防拖拽松手回弹闪烁，服务器新快照回包时自动对齐）
    working_project: Option<MidiProjectView>,
    synced_project_fingerprint: u64,
    // 卷帘与力度条交互态
    roll_drag: Option<RollDrag>,
    velocity_dragging: bool,
    velocity_dirty: bool,
    loop_drag: Option<LoopHandleDrag>,
    keyboard_pressed_pitch: Option<u8>,
    // VU 电平表平滑峰值保持
    meter_peak_l: f32,
    meter_peak_r: f32,
    meter_smooth_l: f32,
    meter_smooth_r: f32,
    // BPM 拖拽暂存标志（拖拽结束一次性保存）
    bpm_dragging: bool,
    // 初始化滚动到中央 C4 附近标志
    initial_scroll_applied: bool,
}

impl Default for MidiStudioState {
    fn default() -> Self {
        Self {
            active_track_id: None,
            selected_note_id: None,
            quantize: QuantizeGrid::Eighth,
            snap_to_scale: false,
            playhead_ms: 0,
            scroll_x_ticks: 0.0,
            scroll_y_px: 0.0,
            pixels_per_beat: 96.0,
            row_height: 18.0,
            new_project_name: "月下新曲".to_owned(),
            selected_video_target_id: String::new(),
            send_to_video_start_ms: 0,
            send_to_video_volume: 0.9,
            show_send_options: false,
            confirm_delete_project_id: None,
            notice: None,
            working_project: None,
            synced_project_fingerprint: 0,
            roll_drag: None,
            velocity_dragging: false,
            velocity_dirty: false,
            loop_drag: None,
            keyboard_pressed_pitch: None,
            meter_peak_l: 0.0,
            meter_peak_r: 0.0,
            meter_smooth_l: 0.0,
            meter_smooth_r: 0.0,
            bpm_dragging: false,
            initial_scroll_applied: false,
        }
    }
}

// ─────────────────────────────── 乐理、换算与 JSON 解析/序列化工具 ───────────────────────────────

/// 计算单个小节包含的 Tick 数（严格按拍号 `time_sig_num / time_sig_den` 与 `ppq` 计算）。
pub fn ticks_per_bar(time_sig_num: u8, time_sig_den: u8, ppq: u32) -> u32 {
    let safe_ppq = ppq.max(24) as u64;
    let num = time_sig_num.clamp(1, 16) as u64;
    let den = match time_sig_den {
        2 | 4 | 8 | 16 => time_sig_den as u64,
        _ => 4,
    };
    ((safe_ppq * 4 * num) / den).max(safe_ppq) as u32
}

/// 将 MIDI Tick 精确换算为毫秒（`BPM` 为每分钟四分音符数）。
pub fn tick_to_ms(tick: u32, bpm: f32, ppq: u32) -> u64 {
    let safe_bpm = bpm.clamp(30.0, 300.0) as f64;
    let safe_ppq = ppq.max(24) as f64;
    ((tick as f64) * 60_000.0 / (safe_bpm * safe_ppq))
        .round()
        .max(0.0) as u64
}

/// 将毫秒精确换算为 MIDI Tick。
pub fn ms_to_tick(ms: u64, bpm: f32, ppq: u32) -> u32 {
    let safe_bpm = bpm.clamp(30.0, 300.0) as f64;
    let safe_ppq = ppq.max(24) as f64;
    ((ms as f64) * safe_bpm * safe_ppq / 60_000.0)
        .round()
        .clamp(0.0, u32::MAX as f64) as u32
}

/// 四舍五入吸附到最近的量化网格线。
pub fn quantize_tick(tick: u32, grid_ticks: u32) -> u32 {
    let g = grid_ticks.max(1) as u64;
    (((tick as u64) + g / 2) / g * g).min(u32::MAX as u64) as u32
}

/// 向下对齐到所在量化网格单元起点（适合画新音符时定位格头）。
pub fn quantize_floor_tick(tick: u32, grid_ticks: u32) -> u32 {
    let g = grid_ticks.max(1);
    (tick / g) * g
}

/// 音符移调并严格钳位到标准 MIDI 范围 `0..=127`。
pub fn transpose_pitch_clamped(pitch: u8, semitones: i16) -> u8 {
    (pitch as i16 + semitones).clamp(0, 127) as u8
}

/// 格式化标准 MIDI 音高名称（60 => `"C4"`，69 => `"A4"`）。
pub fn midi_pitch_name(pitch: u8) -> String {
    let note = NOTE_NAMES[(pitch % 12) as usize];
    let octave = (pitch as i32 / 12) - 1;
    format!("{note}{octave}")
}

/// 判断该 MIDI 音高是否为钢琴黑键。
pub const fn is_black_key(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

/// 电子鼓组轨道钢琴键旁显示的中文鼓件全称（对齐 GM 鼓映射）。
pub fn drum_kit_label(pitch: u8) -> Option<&'static str> {
    match pitch {
        35 => Some("低底鼓 Kick2"),
        36 => Some("底鼓 Kick"),
        37 => Some("边击 Rim"),
        38 => Some("军鼓 Snare"),
        39 => Some("拍手 Clap"),
        40 => Some("电军鼓 ESn"),
        41 => Some("低通鼓 LTom"),
        42 => Some("闭镲 HH"),
        43 => Some("中低通 Tom"),
        44 => Some("踩镲 PedHH"),
        45 => Some("中通鼓 MTom"),
        46 => Some("开镲 OH"),
        47 => Some("高通鼓 HTom"),
        49 => Some("吊镲 Crash"),
        51 => Some("叮叮镲 Ride"),
        56 => Some("牛铃 Bell"),
        _ => None,
    }
}

/// 电子鼓组轨道音符条内部显示的紧凑中文短名。
pub fn drum_kit_short_label(pitch: u8) -> Option<&'static str> {
    match pitch {
        35 | 36 => Some("底鼓"),
        37 => Some("边击"),
        38 | 40 => Some("军鼓"),
        39 => Some("拍手"),
        41 | 43 | 45 | 47 => Some("通鼓"),
        42 | 44 => Some("闭镲"),
        46 => Some("开镲"),
        49 => Some("吊镲"),
        51 => Some("叮镲"),
        56 => Some("牛铃"),
        _ => None,
    }
}

/// 计算工程总 Tick 长度（综合所有音符终点、循环终点与最少 8 小节展示余量）。
pub fn project_total_ticks(project: &MidiProjectView) -> u32 {
    let bar = ticks_per_bar(project.time_sig_num, project.time_sig_den, project.ppq);
    let max_note_end = project
        .tracks
        .iter()
        .flat_map(|t| t.notes.iter())
        .map(|n| n.start_tick.saturating_add(n.duration_tick))
        .max()
        .unwrap_or(0);
    let loop_end = if project.loop_enabled {
        project.loop_end_tick
    } else {
        0
    };
    max_note_end.max(loop_end).max(bar.saturating_mul(4))
}

/// 计算工程总时长（毫秒）。
pub fn project_total_duration_ms(project: &MidiProjectView) -> u64 {
    tick_to_ms(project_total_ticks(project), project.bpm, project.ppq)
}

/// 格式化 `小节.拍.分` 显示（从 1 开始计小节与拍）。
pub fn format_bar_beat(tick: u32, time_sig_num: u8, time_sig_den: u8, ppq: u32) -> String {
    let bar_ticks = ticks_per_bar(time_sig_num, time_sig_den, ppq).max(1);
    let beat_ticks = (bar_ticks / time_sig_num.clamp(1, 16) as u32).max(1);
    let bar = tick / bar_ticks + 1;
    let rem_bar = tick % bar_ticks;
    let beat = rem_bar / beat_ticks + 1;
    let sub = ((rem_bar % beat_ticks) * 4) / beat_ticks + 1;
    format!("{bar:02}.{beat}.{sub}")
}

/// 格式化毫秒为 `MM:SS.cc` 时间码。
pub fn format_timecode(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_secs = total_cs / 100;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    format!("{mins:02}:{secs:02}.{cs:02}")
}

/// 解析 `#RRGGBB` 十六进制轨道色为 `Color32`。
fn parse_hex_color(raw: &str, fallback: Color32) -> Color32 {
    let hex = raw.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return fallback;
    }
    let Ok(r) = u8::from_str_radix(&hex[0..2], 16) else {
        return fallback;
    };
    let Ok(g) = u8::from_str_radix(&hex[2..4], 16) else {
        return fallback;
    };
    let Ok(b) = u8::from_str_radix(&hex[4..6], 16) else {
        return fallback;
    };
    Color32::from_rgb(r, g, b)
}

/// 解析调式根音（兼容整数 `0..=11` 或音名字符串 `"C"`, `"D#"`, `"Eb"`）。
fn parse_scale_root(val: Option<&Value>) -> u8 {
    let Some(v) = val else {
        return 0;
    };
    if let Some(n) = v.as_u64() {
        return (n % 12) as u8;
    }
    if let Some(s) = v.as_str() {
        return match s.trim().to_ascii_uppercase().as_str() {
            "C" => 0,
            "C#" | "DB" => 1,
            "D" => 2,
            "D#" | "EB" => 3,
            "E" => 4,
            "F" => 5,
            "F#" | "GB" => 6,
            "G" => 7,
            "G#" | "AB" => 8,
            "A" => 9,
            "A#" | "BB" => 10,
            "B" => 11,
            _ => 0,
        };
    }
    0
}

/// 解析 Core `/api/v1/midi/projects` 列表响应（兼容 `{ data: { projects } }`、`{ data: [...] }` 与裸数组）。
pub fn parse_midi_projects_json(body: &Value) -> Vec<MidiProjectView> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .get("projects")
        .and_then(Value::as_array)
        .or_else(|| data.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter().filter_map(parse_midi_project_json).collect()
}

/// 解析单个 MIDI 工程对象 JSON（自动拆包 `{ data: ... }` 或 `{ project: ... }`）。
pub fn parse_midi_project_json(val: &Value) -> Option<MidiProjectView> {
    let root = val.get("data").filter(|d| d.is_object()).unwrap_or(val);
    let root = root.get("project").filter(|p| p.is_object()).unwrap_or(root);
    let id = root
        .get("id")
        .or_else(|| root.get("projectId"))
        .and_then(Value::as_str)?
        .to_owned();
    let name = root
        .get("name")
        .or_else(|| root.get("title"))
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_owned();
    let updated_at = root
        .get("updatedAt")
        .or_else(|| root.get("updated_at"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let bpm = root
        .get("bpm")
        .and_then(Value::as_f64)
        .unwrap_or(120.0)
        .clamp(30.0, 300.0) as f32;
    let ppq = root
        .get("ppq")
        .or_else(|| root.get("ticksPerQuarter"))
        .or_else(|| root.get("ticks_per_quarter"))
        .and_then(Value::as_u64)
        .unwrap_or(MIDI_PPQ as u64)
        .clamp(24, 3840) as u32;
    let time_sig_num = root
        .get("timeSigNum")
        .or_else(|| root.get("time_sig_num"))
        .and_then(Value::as_u64)
        .unwrap_or(4)
        .clamp(1, 16) as u8;
    let time_sig_den = root
        .get("timeSigDen")
        .or_else(|| root.get("time_sig_den"))
        .and_then(Value::as_u64)
        .unwrap_or(4) as u8;
    let time_sig_den = match time_sig_den {
        2 | 4 | 8 | 16 => time_sig_den,
        _ => 4,
    };
    let scale_root = parse_scale_root(root.get("scaleRoot").or_else(|| root.get("scale_root")));
    let scale_kind = root
        .get("scaleKind")
        .or_else(|| root.get("scale_kind"))
        .and_then(Value::as_str)
        .map(MidiScaleKind::from_slug)
        .unwrap_or(MidiScaleKind::Chromatic);
    let default_loop_end = ticks_per_bar(time_sig_num, time_sig_den, ppq).saturating_mul(4);
    let loop_enabled = root
        .get("loopEnabled")
        .or_else(|| root.get("loop_enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let loop_start_tick = root
        .get("loopStartTick")
        .or_else(|| root.get("loop_start_tick"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let loop_end_tick = root
        .get("loopEndTick")
        .or_else(|| root.get("loop_end_tick"))
        .and_then(Value::as_u64)
        .unwrap_or(default_loop_end as u64) as u32;
    let loop_end_tick = loop_end_tick.max(loop_start_tick.saturating_add(ppq));

    let undo_count = root
        .get("undoCount")
        .or_else(|| root.get("undo_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let redo_count = root
        .get("redoCount")
        .or_else(|| root.get("redo_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let can_undo = root
        .get("canUndo")
        .or_else(|| root.get("can_undo"))
        .and_then(Value::as_bool)
        .unwrap_or(undo_count > 0);
    let can_redo = root
        .get("canRedo")
        .or_else(|| root.get("can_redo"))
        .and_then(Value::as_bool)
        .unwrap_or(redo_count > 0);

    let tracks = root
        .get("tracks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, t)| parse_track_json(idx, t))
                .collect()
        })
        .unwrap_or_default();

    Some(MidiProjectView {
        id,
        name,
        updated_at,
        bpm,
        ppq,
        time_sig_num,
        time_sig_den,
        scale_root,
        scale_kind,
        loop_enabled,
        loop_start_tick,
        loop_end_tick,
        can_undo,
        can_redo,
        undo_count,
        redo_count,
        tracks,
    })
}

fn parse_track_json(idx: usize, v: &Value) -> MidiTrackView {
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("track-{}", idx + 1));
    let instrument = v
        .get("instrument")
        .and_then(Value::as_str)
        .map(MidiInstrumentKind::from_slug)
        .unwrap_or(MidiInstrumentKind::MoonlightPiano);
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{} {}", instrument.label(), idx + 1));
    let color = v
        .get("colorHex")
        .or_else(|| v.get("color_hex"))
        .or_else(|| v.get("color"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| TRACK_PALETTE[idx % TRACK_PALETTE.len()].to_owned());
    let volume = v
        .get("volume")
        .and_then(Value::as_f64)
        .unwrap_or(0.85)
        .clamp(0.0, 1.5) as f32;
    let pan = v
        .get("pan")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(-1.0, 1.0) as f32;
    let muted = v.get("muted").and_then(Value::as_bool).unwrap_or(false);
    let solo = v.get("solo").and_then(Value::as_bool).unwrap_or(false);
    let notes = v
        .get("notes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(n_idx, n)| parse_note_json(n_idx, n))
                .collect()
        })
        .unwrap_or_default();

    MidiTrackView {
        id,
        name,
        instrument,
        color,
        volume,
        pan,
        muted,
        solo,
        notes,
    }
}

fn parse_note_json(idx: usize, v: &Value) -> MidiNoteView {
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("note-{}", idx + 1));
    let pitch = v
        .get("pitch")
        .or_else(|| v.get("midi"))
        .and_then(Value::as_u64)
        .unwrap_or(60)
        .min(127) as u8;
    let start_tick = v
        .get("startTick")
        .or_else(|| v.get("startTicks"))
        .or_else(|| v.get("start_tick"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let duration_tick = v
        .get("durationTick")
        .or_else(|| v.get("durationTicks"))
        .or_else(|| v.get("duration_tick"))
        .or_else(|| v.get("lengthTick"))
        .and_then(Value::as_u64)
        .unwrap_or((MIDI_PPQ / 2) as u64)
        .max(30) as u32;
    let velocity = v
        .get("velocity")
        .and_then(Value::as_u64)
        .unwrap_or(96)
        .clamp(1, 127) as u8;
    MidiNoteView {
        id,
        pitch,
        start_tick,
        duration_tick,
        velocity,
    }
}

/// 解析 Core `/api/v1/midi/templates` 模板列表响应。
pub fn parse_midi_templates_json(body: &Value) -> Vec<MidiTemplateView> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .get("templates")
        .and_then(Value::as_array)
        .or_else(|| data.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|v| {
            let id = v.get("id").and_then(Value::as_str)?.to_owned();
            let name = v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let description = v
                .get("description")
                .or_else(|| v.get("tagline"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let bpm = v
                .get("bpm")
                .and_then(Value::as_f64)
                .unwrap_or(112.0)
                .clamp(30.0, 300.0) as f32;
            let time_sig_num = v
                .get("timeSigNum")
                .or_else(|| v.get("time_sig_num"))
                .and_then(Value::as_u64)
                .unwrap_or(4)
                .clamp(1, 16) as u8;
            let time_sig_den = v
                .get("timeSigDen")
                .or_else(|| v.get("time_sig_den"))
                .and_then(Value::as_u64)
                .unwrap_or(4) as u8;
            let scale_root =
                parse_scale_root(v.get("scaleRoot").or_else(|| v.get("scale_root")));
            let scale_kind = v
                .get("scaleKind")
                .or_else(|| v.get("scale_kind"))
                .and_then(Value::as_str)
                .map(MidiScaleKind::from_slug)
                .unwrap_or(MidiScaleKind::Major);
            let scale_label = v
                .get("scaleLabel")
                .or_else(|| v.get("scale_label"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{} {}",
                        NOTE_NAMES[(scale_root % 12) as usize],
                        scale_kind.label()
                    )
                });
            let track_count = v
                .get("trackCount")
                .or_else(|| v.get("track_count"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .or_else(|| v.get("tracks").and_then(Value::as_array).map(Vec::len))
                .unwrap_or(3);
            let duration_ms = v
                .get("durationMs")
                .or_else(|| v.get("duration_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            Some(MidiTemplateView {
                id,
                name,
                description,
                bpm,
                scale_label,
                time_sig_num,
                time_sig_den,
                scale_root,
                scale_kind,
                track_count,
                duration_ms,
            })
        })
        .collect()
}

/// 后端模板尚未到达时的 4 套原创兜底作曲模板（ID 与后端 `midi_service::BUILTIN_TEMPLATES` 严格一致）。
pub fn fallback_midi_templates() -> Vec<MidiTemplateView> {
    vec![
        MidiTemplateView {
            id: "moonlight_nocturne".to_owned(),
            name: "月影夜曲 · D 小调".to_owned(),
            description: "温柔抒情的 104 BPM 夜间编曲，含月影钢琴、月光八音盒、星云铺底与深潜贝斯。".to_owned(),
            bpm: 104.0,
            scale_label: "D 小调".to_owned(),
            time_sig_num: 4,
            time_sig_den: 4,
            scale_root: 2, // D
            scale_kind: MidiScaleKind::Minor,
            track_count: 4,
            duration_ms: 18_462,
        },
        MidiTemplateView {
            id: "starlight_waltz".to_owned(),
            name: "星环漫步 · C Lydian".to_owned(),
            description: "3/4 拍梦幻星际圆舞曲，含星辰竖琴琶音、柔电钢主旋律、弦乐合奏与轻盈鼓点。".to_owned(),
            bpm: 108.0,
            scale_label: "C Lydian".to_owned(),
            time_sig_num: 3,
            time_sig_den: 4,
            scale_root: 0, // C
            scale_kind: MidiScaleKind::Lydian,
            track_count: 4,
            duration_ms: 13_333,
        },
        MidiTemplateView {
            id: "cyber_pulse".to_owned(),
            name: "赛博脉冲 · F 小调".to_owned(),
            description: "128 BPM 霓虹电子脉冲律动，含切分电钢和弦、八度滚动贝斯与完整电子鼓组。".to_owned(),
            bpm: 128.0,
            scale_label: "F 小调".to_owned(),
            time_sig_num: 4,
            time_sig_den: 4,
            scale_root: 5, // F
            scale_kind: MidiScaleKind::Minor,
            track_count: 3,
            duration_ms: 15_000,
        },
        MidiTemplateView {
            id: "dawn_overture".to_owned(),
            name: "晨曦序曲 · G 大调".to_owned(),
            description: "96 BPM 明亮温暖的晨光序曲，含钢琴主奏、渐进弦乐合奏与清露竖琴织体。".to_owned(),
            bpm: 96.0,
            scale_label: "G 大调".to_owned(),
            time_sig_num: 4,
            time_sig_den: 4,
            scale_root: 7, // G
            scale_kind: MidiScaleKind::Major,
            track_count: 3,
            duration_ms: 20_000,
        },
    ]
}

/// 将 [`MidiProjectView`] 序列化为 `PUT /api/v1/midi/projects/{id}` 的标准 JSON 载荷。
pub fn project_to_update_payload(project: &MidiProjectView) -> Value {
    let tracks_json: Vec<Value> = project
        .tracks
        .iter()
        .enumerate()
        .map(|(idx, track)| {
            let notes_json: Vec<Value> = track
                .notes
                .iter()
                .map(|note| {
                    json!({
                        "id": note.id,
                        "pitch": note.pitch.min(127),
                        "startTick": note.start_tick,
                        "durationTick": note.duration_tick.max(30),
                        "velocity": note.velocity.clamp(1, 127),
                    })
                })
                .collect();
            let channel: u8 = if track.instrument.is_drum() {
                9
            } else {
                let raw = (idx % 15) as u8;
                if raw >= 9 { raw + 1 } else { raw }
            };
            json!({
                "id": track.id,
                "name": track.name,
                "instrument": track.instrument.slug(),
                "channel": channel,
                "colorHex": track.color,
                "volume": track.volume.clamp(0.0, 1.5),
                "pan": track.pan.clamp(-1.0, 1.0),
                "muted": track.muted,
                "solo": track.solo,
                "notes": notes_json,
            })
        })
        .collect();

    json!({
        "name": project.name,
        "bpm": project.bpm.clamp(30.0, 300.0),
        "timeSigNum": project.time_sig_num.clamp(1, 16),
        "timeSigDen": project.time_sig_den,
        "scaleRoot": project.scale_root % 12,
        "scaleKind": project.scale_kind.slug(),
        "loopEnabled": project.loop_enabled,
        "loopStartTick": project.loop_start_tick,
        "loopEndTick": project.loop_end_tick.max(project.loop_start_tick.saturating_add(project.ppq.max(24))),
        "tracks": tracks_json,
    })
}

/// 为服务器工程快照生成稳定内容指纹，用于判断后端是否回传了新版本或切换了工程。
fn project_fingerprint(p: &MidiProjectView) -> u64 {
    let mut h = DefaultHasher::new();
    p.id.hash(&mut h);
    p.name.hash(&mut h);
    p.updated_at.hash(&mut h);
    p.bpm.to_bits().hash(&mut h);
    p.ppq.hash(&mut h);
    p.time_sig_num.hash(&mut h);
    p.time_sig_den.hash(&mut h);
    p.scale_root.hash(&mut h);
    p.scale_kind.hash(&mut h);
    p.loop_enabled.hash(&mut h);
    p.loop_start_tick.hash(&mut h);
    p.loop_end_tick.hash(&mut h);
    p.undo_count.hash(&mut h);
    p.redo_count.hash(&mut h);
    p.tracks.len().hash(&mut h);
    for t in &p.tracks {
        t.id.hash(&mut h);
        t.name.hash(&mut h);
        t.instrument.hash(&mut h);
        t.color.hash(&mut h);
        t.volume.to_bits().hash(&mut h);
        t.pan.to_bits().hash(&mut h);
        t.muted.hash(&mut h);
        t.solo.hash(&mut h);
        t.notes.len().hash(&mut h);
        for n in &t.notes {
            n.id.hash(&mut h);
            n.pitch.hash(&mut h);
            n.start_tick.hash(&mut h);
            n.duration_tick.hash(&mut h);
            n.velocity.hash(&mut h);
        }
    }
    h.finish()
}

fn push_save_action(project: &MidiProjectView, actions: &mut Vec<MidiStudioAction>) {
    actions.push(MidiStudioAction::SaveProject {
        project_id: project.id.clone(),
        payload: project_to_update_payload(project),
    });
}

fn emit_preview(
    track: &MidiTrackView,
    pitch: u8,
    velocity: u8,
    duration_ms: u32,
    actions: &mut Vec<MidiStudioAction>,
) {
    actions.push(MidiStudioAction::PreviewNote {
        instrument: track.instrument.slug().to_owned(),
        pitch: pitch.min(127),
        velocity: velocity.clamp(1, 127),
        duration_ms: duration_ms.clamp(80, 2000),
        pan: track.pan.clamp(-1.0, 1.0),
    });
}

fn loop_range_ms(project: &MidiProjectView) -> Option<(u64, u64)> {
    if !project.loop_enabled {
        return None;
    }
    let start = tick_to_ms(project.loop_start_tick, project.bpm, project.ppq);
    let end = tick_to_ms(project.loop_end_tick, project.bpm, project.ppq);
    (end > start).then_some((start, end))
}

fn set_notice(ui: &egui::Ui, state: &mut MidiStudioState, msg: impl Into<String>) {
    let now = ui.ctx().input(|i| i.time);
    state.notice = Some((msg.into(), now));
}

// ─────────────────────────────── 主绘制入口 ───────────────────────────────

/// 绘制月光液态玻璃 60fps 专业 MIDI 编曲工坊，返回需要宿主异步执行的全部动作。
pub fn draw_midi_studio(
    ui: &mut egui::Ui,
    state: &mut MidiStudioState,
    ctx: &MidiStudioContext<'_>,
) -> Vec<MidiStudioAction> {
    let mut actions = Vec::new();

    // 1. 同步外部工程快照到本地 60fps 乐观编辑缓冲
    let server_project = resolve_current_project(ctx);
    match server_project {
        Some(proj) => {
            let fp = project_fingerprint(proj);
            let is_interacting = state.roll_drag.is_some()
                || state.velocity_dragging
                || state.loop_drag.is_some()
                || state.bpm_dragging;
            let switched_project = state
                .working_project
                .as_ref()
                .is_none_or(|cur| cur.id != proj.id);
            if switched_project || (!is_interacting && fp != state.synced_project_fingerprint) {
                state.working_project = Some(proj.clone());
                state.synced_project_fingerprint = fp;
                if switched_project {
                    state.selected_note_id = None;
                    state.confirm_delete_project_id = None;
                    state.active_track_id = proj.tracks.first().map(|t| t.id.clone());
                    state.scroll_x_ticks = 0.0;
                    state.playhead_ms = 0;
                    state.initial_scroll_applied = false;
                }
            }
        }
        None => {
            state.working_project = None;
            state.synced_project_fingerprint = 0;
            state.active_track_id = None;
            state.selected_note_id = None;
        }
    }

    // 自动选中首个可用视频工程目标
    if !ctx.video_targets.is_empty()
        && !ctx
            .video_targets
            .iter()
            .any(|v| v.id == state.selected_video_target_id)
    {
        state.selected_video_target_id = ctx.video_targets[0].id.to_owned();
    }

    // 播放中以宿主音频时钟实时同步播放头，并请求 60fps 平滑重绘
    if ctx.is_playing {
        state.playhead_ms = ctx.playback_ms;
        ui.ctx().request_repaint();
    }

    // 更新立体声 VU 电平表平滑包络与峰值保持
    update_vu_meters(ui, state, ctx.meter_left, ctx.meter_right);

    // 保证活动轨道有效
    if let Some(proj) = state.working_project.as_ref() {
        let valid_track = state
            .active_track_id
            .as_deref()
            .is_some_and(|tid| proj.tracks.iter().any(|t| t.id == tid));
        if !valid_track {
            state.active_track_id = proj.tracks.first().map(|t| t.id.clone());
            state.selected_note_id = None;
        }
    }

    // 2. 全局快捷键调度（仅非文本输入焦点时生效）
    handle_midi_shortcuts(ui, state, ctx, &mut actions);

    // 3. 顶部月光走带栏
    let templates_storage: Vec<MidiTemplateView>;
    let templates: &[MidiTemplateView] = if ctx.templates.is_empty() {
        templates_storage = fallback_midi_templates();
        &templates_storage
    } else {
        ctx.templates
    };
    draw_transport_header(ui, state, ctx, templates, &mut actions);

    ui.add_space(theme::space::S);

    // 4. 若尚无工程则展示月光空态创作引导卡片
    if state.working_project.is_none() {
        draw_empty_studio_state(ui, state, templates, &mut actions);
        return actions;
    }

    // 5. 主体双栏：左 240px 多轨轨道区 + 右侧自适应 60fps 钢琴卷帘与底部 76px 力度条
    let avail = ui.available_size();
    let total_w = avail.x.max(640.0);
    let total_h = avail.y.max(420.0);
    let gap = theme::space::S;
    let sidebar_w = TRACK_SIDEBAR_WIDTH.min((total_w * 0.28).max(200.0));
    let editor_w = (total_w - sidebar_w - gap).max(360.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        ui.allocate_ui_with_layout(
            vec2(sidebar_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_tracks_sidebar(ui, state, total_h, &mut actions);
            },
        );

        ui.allocate_ui_with_layout(
            vec2(editor_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                draw_piano_roll_and_velocity(ui, state, ctx, editor_w, total_h, &mut actions);
            },
        );
    });

    actions
}

fn resolve_current_project<'a>(ctx: &'a MidiStudioContext<'a>) -> Option<&'a MidiProjectView> {
    if let Some(sel) = ctx.selected_project_id {
        if let Some(found) = ctx.projects.iter().find(|p| p.id == sel) {
            return Some(found);
        }
    }
    ctx.projects.first()
}

fn update_vu_meters(ui: &egui::Ui, state: &mut MidiStudioState, left: f32, right: f32) {
    let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.001, 0.05);
    let target_l = if left.is_finite() {
        left.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let target_r = if right.is_finite() {
        right.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // 电平条快起慢落，呈现真实模拟表头质感
    let speed_l = if target_l >= state.meter_smooth_l { 28.0 } else { 9.0 };
    let speed_r = if target_r >= state.meter_smooth_r { 28.0 } else { 9.0 };
    state.meter_smooth_l = theme::damp(state.meter_smooth_l, target_l, speed_l, dt);
    state.meter_smooth_r = theme::damp(state.meter_smooth_r, target_r, speed_r, dt);

    if state.meter_smooth_l >= state.meter_peak_l {
        state.meter_peak_l = state.meter_smooth_l;
    } else {
        state.meter_peak_l = (state.meter_peak_l - dt * 0.42).max(state.meter_smooth_l);
    }
    if state.meter_smooth_r >= state.meter_peak_r {
        state.meter_peak_r = state.meter_smooth_r;
    } else {
        state.meter_peak_r = (state.meter_peak_r - dt * 0.42).max(state.meter_smooth_r);
    }

    if state.meter_smooth_l > 0.004
        || state.meter_smooth_r > 0.004
        || state.meter_peak_l > 0.004
        || state.meter_peak_r > 0.004
    {
        ui.ctx().request_repaint();
    }
}

// ─────────────────────────────── 全局快捷键引擎 ───────────────────────────────

fn handle_midi_shortcuts(
    ui: &egui::Ui,
    state: &mut MidiStudioState,
    ctx: &MidiStudioContext<'_>,
    actions: &mut Vec<MidiStudioAction>,
) {
    if ui.ctx().wants_keyboard_input() {
        return;
    }
    let Some(project) = state.working_project.as_mut() else {
        return;
    };

    let (ctrl, shift, alt, key_space, key_delete, key_z, key_y, key_up, key_down) =
        ui.ctx().input(|i| {
            let m = i.modifiers;
            (
                m.command || m.ctrl,
                m.shift,
                m.alt,
                i.key_pressed(Key::Space),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::Z),
                i.key_pressed(Key::Y),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
            )
        });

    // Ctrl+Z 撤回 / Ctrl+Y 或 Ctrl+Shift+Z 恢复
    if ctrl && !alt && !shift && key_z {
        if project.can_undo {
            actions.push(MidiStudioAction::UndoProject {
                project_id: project.id.clone(),
            });
            set_notice(ui, state, "已撤回上一步编曲操作");
        }
        return;
    }
    if ctrl && !alt && (key_y || (shift && key_z)) {
        if project.can_redo {
            actions.push(MidiStudioAction::RedoProject {
                project_id: project.id.clone(),
            });
            set_notice(ui, state, "已恢复已撤回操作");
        }
        return;
    }

    if ctrl || alt {
        return;
    }

    // Space：播放 / 暂停
    if key_space {
        if ctx.is_playing {
            actions.push(MidiStudioAction::StopPlayback);
        } else {
            let start_ms = if project.loop_enabled {
                let loop_start = tick_to_ms(project.loop_start_tick, project.bpm, project.ppq);
                let loop_end = tick_to_ms(project.loop_end_tick, project.bpm, project.ppq);
                if state.playhead_ms >= loop_end || state.playhead_ms < loop_start {
                    loop_start
                } else {
                    state.playhead_ms
                }
            } else {
                let total = project_total_duration_ms(project);
                if state.playhead_ms >= total {
                    0
                } else {
                    state.playhead_ms
                }
            };
            state.playhead_ms = start_ms;
            actions.push(MidiStudioAction::RenderAndPlay {
                project_id: project.id.clone(),
                start_ms,
                loop_range_ms: loop_range_ms(project),
            });
        }
        return;
    }

    // Delete / Backspace：删除当前选中音符
    if key_delete {
        if let (Some(track_id), Some(note_id)) = (
            state.active_track_id.as_deref(),
            state.selected_note_id.clone(),
        ) {
            if let Some(track) = project.tracks.iter_mut().find(|t| t.id == track_id) {
                let before = track.notes.len();
                track.notes.retain(|n| n.id != note_id);
                if track.notes.len() < before {
                    state.selected_note_id = None;
                    push_save_action(project, actions);
                    set_notice(ui, state, "已删除选中音符");
                }
            }
        }
        return;
    }

    // ↑ / ↓：移高/低半音（Shift+↑/↓ 移一个八度 ±12 半音）
    if key_up || key_down {
        let delta: i16 = match (key_up, shift) {
            (true, false) => 1,
            (true, true) => 12,
            (false, false) => -1,
            (false, true) => -12,
        };
        if let (Some(track_id), Some(note_id)) = (
            state.active_track_id.as_deref(),
            state.selected_note_id.as_deref(),
        ) {
            let mut preview_info: Option<(MidiInstrumentKind, f32, u8, u8)> = None;
            let mut changed = false;
            if let Some(track) = project.tracks.iter_mut().find(|t| t.id == track_id) {
                let instrument = track.instrument;
                let pan = track.pan;
                if let Some(note) = track.notes.iter_mut().find(|n| n.id == note_id) {
                    let next_pitch = transpose_pitch_clamped(note.pitch, delta);
                    if next_pitch != note.pitch {
                        note.pitch = next_pitch;
                        changed = true;
                        preview_info = Some((instrument, pan, next_pitch, note.velocity));
                    }
                }
            }
            if changed {
                push_save_action(project, actions);
                if let Some((instrument, pan, pitch, velocity)) = preview_info {
                    actions.push(MidiStudioAction::PreviewNote {
                        instrument: instrument.slug().to_owned(),
                        pitch,
                        velocity: velocity.clamp(1, 127),
                        duration_ms: 280,
                        pan: pan.clamp(-1.0, 1.0),
                    });
                    set_notice(
                        ui,
                        state,
                        format!("音符已移调至 {}", midi_pitch_name(pitch)),
                    );
                }
            }
        }
    }
}

// ─────────────────────────────── 顶部月光走带栏 ───────────────────────────────

fn draw_transport_header(
    ui: &mut egui::Ui,
    state: &mut MidiStudioState,
    ctx: &MidiStudioContext<'_>,
    templates: &[MidiTemplateView],
    actions: &mut Vec<MidiStudioAction>,
) {
    let frame = egui::Frame::new()
        .fill(theme::GLASS)
        .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(236, 232, 255, 68),
        ))
        .inner_margin(Margin::symmetric(12, 8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(10, 8, 40, 128),
        });

    let inner = frame.show(ui, |ui| {
        // ── 第一行：工坊标题、工程切换、新建/模板/删除、导入导出与一键送入视频工坊 ──
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

            // 月光星芒徽标
            let (badge_rect, _) = ui.allocate_exact_size(vec2(18.0, 22.0), Sense::hover());
            theme::sparkle(ui.painter(), badge_rect.center(), 7.0, theme::LAVENDER);
            ui.label(
                RichText::new("月光 MIDI 编曲工坊")
                    .size(theme::text::SUBTITLE)
                    .color(theme::INK)
                    .strong(),
            );

            ui.separator();

            // 工程切换下拉框
            let current_name = state
                .working_project
                .as_ref()
                .map(|p| p.name.as_str())
                .unwrap_or("请选择工程");
            egui::ComboBox::from_id_salt("midi_project_selector")
                .width(154.0)
                .selected_text(RichText::new(current_name).size(theme::text::CAPTION).color(theme::INK))
                .show_ui(ui, |ui| {
                    if ctx.projects.is_empty() {
                        ui.label(
                            RichText::new("暂无 MIDI 工程")
                                .size(theme::text::CAPTION)
                                .color(theme::FAINT),
                        );
                    } else {
                        for proj in ctx.projects {
                            let selected = state
                                .working_project
                                .as_ref()
                                .is_some_and(|cur| cur.id == proj.id);
                            let label = format!("{} ({:.0} BPM)", proj.name, proj.bpm);
                            if ui.selectable_label(selected, label).clicked() {
                                actions.push(MidiStudioAction::SelectProject {
                                    id: proj.id.clone(),
                                });
                            }
                        }
                    }
                });

            if theme::pill_button(ui, "刷新", false, vec2(46.0, 26.0)).clicked() {
                actions.push(MidiStudioAction::RefreshProjects);
            }

            // 新建空白工程按钮
            if theme::pill_button(ui, "+ 新建", false, vec2(58.0, 26.0))
                .on_hover_text("新建空白四轨 MIDI 工程")
                .clicked()
            {
                let next_idx = ctx.projects.len() + 1;
                let base_name = if state.new_project_name.trim().is_empty() {
                    format!("月下新曲 {next_idx}")
                } else {
                    format!("{} {next_idx}", state.new_project_name.trim())
                };
                actions.push(MidiStudioAction::CreateProject {
                    name: base_name,
                    bpm: 112.0,
                    template_id: None,
                });
            }

            // 4 套原创模板一键生成下拉菜单
            ui.menu_button(
                RichText::new("原创模板 ▾")
                    .size(theme::text::CAPTION)
                    .color(theme::LAVENDER),
                |ui| {
                    ui.set_min_width(248.0);
                    ui.label(
                        RichText::new("选择原创模板一键生成多轨编曲")
                            .size(theme::text::MICRO)
                            .color(theme::FAINT),
                    );
                    ui.separator();
                    for tpl in templates {
                        let btn_text = format!(
                            "{}  ·  {:.0} BPM ({}/{})",
                            tpl.name, tpl.bpm, tpl.time_sig_num, tpl.time_sig_den
                        );
                        let resp = ui.button(
                            RichText::new(btn_text)
                                .size(theme::text::CAPTION)
                                .color(theme::INK),
                        );
                        if !tpl.description.is_empty() {
                            ui.label(
                                RichText::new(&tpl.description)
                                    .size(theme::text::MICRO)
                                    .color(theme::FAINT),
                            );
                        }
                        if resp.clicked() {
                            actions.push(MidiStudioAction::CreateProject {
                                name: tpl.name.clone(),
                                bpm: tpl.bpm,
                                template_id: Some(tpl.id.clone()),
                            });
                            ui.close_menu();
                        }
                        ui.add_space(3.0);
                    }
                },
            );

            // 删除当前工程（防误触二次确认）
            if let Some(proj_id) = state.working_project.as_ref().map(|p| p.id.clone()) {
                let confirming = state.confirm_delete_project_id.as_deref() == Some(proj_id.as_str());
                let del_label = if confirming { "确认删除?" } else { "删除" };
                let del_resp = compact_tone_button(
                    ui,
                    del_label,
                    if confirming { theme::ERR } else { theme::DIM },
                    confirming,
                );
                if del_resp.clicked() {
                    if confirming {
                        state.confirm_delete_project_id = None;
                        actions.push(MidiStudioAction::DeleteProject { id: proj_id });
                    } else {
                        state.confirm_delete_project_id = Some(proj_id);
                    }
                }
            }

            ui.separator();

            // 导入 .mid / 导出 .mid
            if theme::pill_button(ui, "导入 .mid", false, vec2(74.0, 26.0))
                .on_hover_text("从本地导入标准 MIDI (.mid) 乐曲文件")
                .clicked()
            {
                if let Some(file) = rfd::FileDialog::new()
                    .set_title("选择要导入的 MIDI 文件")
                    .add_filter("MIDI 乐曲文件", &["mid", "midi"])
                    .pick_file()
                {
                    actions.push(MidiStudioAction::ImportMid { file });
                }
            }

            if let Some(proj) = state.working_project.as_ref() {
                if theme::pill_button(ui, "导出 .mid", false, vec2(74.0, 26.0))
                    .on_hover_text("将当前工程导出为标准多轨 .mid 文件")
                    .clicked()
                {
                    let safe_stem = proj
                        .name
                        .chars()
                        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
                        .collect::<String>();
                    let default_name = format!(
                        "{}.mid",
                        if safe_stem.trim().is_empty() {
                            "moonlight-midi"
                        } else {
                            safe_stem.trim()
                        }
                    );
                    if let Some(destination) = rfd::FileDialog::new()
                        .set_title("导出标准 MIDI 文件")
                        .set_file_name(&default_name)
                        .add_filter("MIDI 乐曲文件", &["mid"])
                        .save_file()
                    {
                        actions.push(MidiStudioAction::ExportMid {
                            project_id: proj.id.clone(),
                            destination,
                        });
                    }
                }
            }

            ui.separator();

            // 一键直通视频工坊区：选择目标视频工程 + 醒目流光胶囊按钮「送入视频 A1 轨」
            let selected_video_name = ctx
                .video_targets
                .iter()
                .find(|v| v.id == state.selected_video_target_id)
                .map(|v| v.name)
                .unwrap_or("暂无视频工程");

            egui::ComboBox::from_id_salt("midi_target_video_project")
                .width(136.0)
                .selected_text(
                    RichText::new(selected_video_name)
                        .size(theme::text::CAPTION)
                        .color(if ctx.video_targets.is_empty() {
                            theme::FAINT
                        } else {
                            theme::INK
                        }),
                )
                .show_ui(ui, |ui| {
                    if ctx.video_targets.is_empty() {
                        ui.label(
                            RichText::new("请先在视频工坊新建工程")
                                .size(theme::text::CAPTION)
                                .color(theme::FAINT),
                        );
                    } else {
                        for vt in ctx.video_targets {
                            let selected = state.selected_video_target_id == vt.id;
                            if ui.selectable_label(selected, vt.name).clicked() {
                                state.selected_video_target_id = vt.id.to_owned();
                            }
                        }
                    }
                });

            // 可选入点/音量小微调开关
            if compact_tone_button(
                ui,
                "参数",
                if state.show_send_options {
                    theme::ACCENT
                } else {
                    theme::FAINT
                },
                state.show_send_options,
            )
            .on_hover_text("设置送入视频 A1 轨的起始入点与配乐音量")
            .clicked()
            {
                state.show_send_options = !state.show_send_options;
            }

            let can_send_video = state.working_project.is_some()
                && !ctx.video_targets.is_empty()
                && !state.selected_video_target_id.is_empty();
            if glowing_send_video_button(ui, "送入视频 A1 轨", can_send_video)
                .on_hover_text("自动将当前 MIDI 编曲合成为立体声配乐并一键挂载到视频工坊 A1 音轨")
                .clicked()
            {
                if let Some(proj) = state.working_project.as_ref() {
                    actions.push(MidiStudioAction::SendToVideo {
                        midi_project_id: proj.id.clone(),
                        video_project_id: state.selected_video_target_id.clone(),
                        start_ms: state.send_to_video_start_ms,
                        volume: state.send_to_video_volume.clamp(0.0, 2.0),
                    });
                    set_notice(ui, state, "正在合成配乐并送入视频 A1 轨…");
                }
            }
        });

        // 展开式「送入视频 A1 轨」入点/音量微调条
        if state.show_send_options {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("视频 A1 入点 (秒)：")
                        .size(theme::text::MICRO)
                        .color(theme::DIM),
                );
                let mut start_sec = state.send_to_video_start_ms as f64 / 1000.0;
                if ui
                    .add(
                        egui::DragValue::new(&mut start_sec)
                            .range(0.0..=3600.0)
                            .speed(0.1)
                            .fixed_decimals(1),
                    )
                    .changed()
                {
                    state.send_to_video_start_ms = (start_sec.max(0.0) * 1000.0).round() as u64;
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new("配乐音量：")
                        .size(theme::text::MICRO)
                        .color(theme::DIM),
                );
                ui.add(
                    egui::Slider::new(&mut state.send_to_video_volume, 0.0..=1.5)
                        .fixed_decimals(2),
                );
            });
        }

        // 若没有工程，第二行走带栏略过
        if state.working_project.is_none() {
            return;
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        // ── 第二行：走带按钮、时间码、BPM/拍号、量化/调式护航、撤回/恢复与立体声 VU 电平表 ──
        let mut save_requested = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);

            let Some(project) = state.working_project.as_mut() else {
                return;
            };

            // ▶ 播放 / ⏸ 暂停
            let play_label = if ctx.is_rendering {
                "合成中…"
            } else if ctx.is_playing {
                "⏸ 暂停"
            } else {
                "▶ 播放"
            };
            if theme::pill_button(ui, play_label, ctx.is_playing, vec2(74.0, 28.0))
                .on_hover_text("播放或暂停当前编曲（快捷键：Space）")
                .clicked()
            {
                if ctx.is_playing {
                    actions.push(MidiStudioAction::StopPlayback);
                } else {
                    let start_ms = if project.loop_enabled {
                        let ls = tick_to_ms(project.loop_start_tick, project.bpm, project.ppq);
                        let le = tick_to_ms(project.loop_end_tick, project.bpm, project.ppq);
                        if state.playhead_ms >= le || state.playhead_ms < ls {
                            ls
                        } else {
                            state.playhead_ms
                        }
                    } else {
                        let total = project_total_duration_ms(project);
                        if state.playhead_ms >= total {
                            0
                        } else {
                            state.playhead_ms
                        }
                    };
                    state.playhead_ms = start_ms;
                    actions.push(MidiStudioAction::RenderAndPlay {
                        project_id: project.id.clone(),
                        start_ms,
                        loop_range_ms: loop_range_ms(project),
                    });
                }
            }

            // ⏹ 停止
            if theme::pill_button(ui, "⏹ 停止", false, vec2(68.0, 28.0))
                .on_hover_text("停止播放并将播放头复位到起点")
                .clicked()
            {
                actions.push(MidiStudioAction::StopPlayback);
                state.playhead_ms = if project.loop_enabled {
                    tick_to_ms(project.loop_start_tick, project.bpm, project.ppq)
                } else {
                    0
                };
            }

            // 🔁 循环开关
            if theme::pill_button(ui, "🔁 循环", project.loop_enabled, vec2(70.0, 28.0))
                .on_hover_text("开启/关闭区间循环播放（可在时间标尺上拖动循环起止点）")
                .clicked()
            {
                project.loop_enabled = !project.loop_enabled;
                if project.loop_end_tick <= project.loop_start_tick {
                    project.loop_end_tick = project.loop_start_tick.saturating_add(
                        ticks_per_bar(project.time_sig_num, project.time_sig_den, project.ppq)
                            .saturating_mul(4),
                    );
                }
                save_requested = true;
            }

            // 实时位置小节.拍 + 时间码暗槽
            let cur_ms = if ctx.is_playing {
                ctx.playback_ms
            } else {
                state.playhead_ms
            };
            let cur_tick = ms_to_tick(cur_ms, project.bpm, project.ppq);
            let clock_text = format!(
                "{}  |  {}",
                format_bar_beat(cur_tick, project.time_sig_num, project.time_sig_den, project.ppq),
                format_timecode(cur_ms)
            );
            egui::Frame::new()
                .fill(theme::GLASS_LO)
                .corner_radius(CornerRadius::same(8))
                .stroke(Stroke::new(1.0_f32, theme::EDGE))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(clock_text)
                            .size(theme::text::CAPTION)
                            .color(theme::INK)
                            .monospace(),
                    );
                });

            ui.separator();

            // BPM 拖拽数值框（30..=300）
            ui.label(
                RichText::new("BPM")
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
            let bpm_resp = ui.add(
                egui::DragValue::new(&mut project.bpm)
                    .range(30.0..=300.0)
                    .speed(0.5)
                    .fixed_decimals(1),
            );
            if bpm_resp.drag_started() {
                state.bpm_dragging = true;
            }
            if bpm_resp.drag_stopped()
                || (bpm_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
            {
                state.bpm_dragging = false;
                project.bpm = project.bpm.clamp(30.0, 300.0);
                save_requested = true;
            } else if !bpm_resp.dragged() && state.bpm_dragging {
                state.bpm_dragging = false;
                save_requested = true;
            }

            // 拍号（4/4, 3/4, 6/8）
            let sig_label = format!("{}/{}", project.time_sig_num, project.time_sig_den);
            egui::ComboBox::from_id_salt("midi_time_signature")
                .width(58.0)
                .selected_text(RichText::new(&sig_label).size(theme::text::CAPTION).color(theme::INK))
                .show_ui(ui, |ui| {
                    for (num, den, title) in [(4u8, 4u8, "4/4"), (3, 4, "3/4"), (6, 8, "6/8")] {
                        let selected = project.time_sig_num == num && project.time_sig_den == den;
                        if ui.selectable_label(selected, title).clicked() && !selected {
                            project.time_sig_num = num;
                            project.time_sig_den = den;
                            save_requested = true;
                        }
                    }
                });

            ui.separator();

            // 量化网格下拉（1/4 拍 / 1/8 拍 / 1/16 拍 / 1/8 三连音）
            ui.label(
                RichText::new("量化")
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
            egui::ComboBox::from_id_salt("midi_quantize_grid")
                .width(86.0)
                .selected_text(
                    RichText::new(state.quantize.label())
                        .size(theme::text::CAPTION)
                        .color(theme::INK),
                )
                .show_ui(ui, |ui| {
                    for q in QuantizeGrid::ALL {
                        if ui
                            .selectable_label(state.quantize == q, q.label())
                            .clicked()
                        {
                            state.quantize = q;
                        }
                    }
                });

            // 调式音阶根音（C..B）
            ui.label(
                RichText::new("调式")
                    .size(theme::text::MICRO)
                    .color(theme::FAINT),
            );
            let root_name = NOTE_NAMES[(project.scale_root % 12) as usize];
            egui::ComboBox::from_id_salt("midi_scale_root")
                .width(48.0)
                .selected_text(RichText::new(root_name).size(theme::text::CAPTION).color(theme::INK))
                .show_ui(ui, |ui| {
                    for (idx, name) in NOTE_NAMES.iter().enumerate() {
                        let r = idx as u8;
                        if ui
                            .selectable_label(project.scale_root % 12 == r, *name)
                            .clicked()
                        {
                            project.scale_root = r;
                            save_requested = true;
                        }
                    }
                });

            // 调式种类下拉
            egui::ComboBox::from_id_salt("midi_scale_kind")
                .width(102.0)
                .selected_text(
                    RichText::new(project.scale_kind.label())
                        .size(theme::text::CAPTION)
                        .color(theme::INK),
                )
                .show_ui(ui, |ui| {
                    for kind in MidiScaleKind::ALL {
                        if ui
                            .selectable_label(project.scale_kind == kind, kind.label())
                            .clicked()
                        {
                            project.scale_kind = kind;
                            save_requested = true;
                        }
                    }
                });

            // 调内吸附微开关（开启后画音符与拖动音高自动落入调内音阶）
            if project.scale_kind != MidiScaleKind::Chromatic {
                if compact_tone_button(
                    ui,
                    if state.snap_to_scale { "锁调内" } else { "仅高亮" },
                    if state.snap_to_scale {
                        theme::OK
                    } else {
                        theme::DIM
                    },
                    state.snap_to_scale,
                )
                .on_hover_text("开启「锁调内」后，绘制和拖动音符会自动吸附到当前调式音阶内")
                .clicked()
                {
                    state.snap_to_scale = !state.snap_to_scale;
                }
            }

            ui.separator();

            // ↩ 撤回 (N) / ↪ 恢复 (M)
            let undo_label = format!("↩ 撤回 ({})", project.undo_count);
            if ui
                .add_enabled(
                    project.can_undo,
                    egui::Button::new(
                        RichText::new(undo_label)
                            .size(theme::text::CAPTION)
                            .color(if project.can_undo {
                                theme::INK
                            } else {
                                theme::FAINT
                            }),
                    )
                    .fill(theme::GLASS_LO)
                    .stroke(Stroke::new(1.0_f32, theme::EDGE))
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_hover_text("撤回上一步编曲编辑（Ctrl+Z）")
                .clicked()
            {
                actions.push(MidiStudioAction::UndoProject {
                    project_id: project.id.clone(),
                });
            }

            let redo_label = format!("↪ 恢复 ({})", project.redo_count);
            if ui
                .add_enabled(
                    project.can_redo,
                    egui::Button::new(
                        RichText::new(redo_label)
                            .size(theme::text::CAPTION)
                            .color(if project.can_redo {
                                theme::INK
                            } else {
                                theme::FAINT
                            }),
                    )
                    .fill(theme::GLASS_LO)
                    .stroke(Stroke::new(1.0_f32, theme::EDGE))
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_hover_text("恢复已撤回编辑（Ctrl+Y / Ctrl+Shift+Z）")
                .clicked()
            {
                actions.push(MidiStudioAction::RedoProject {
                    project_id: project.id.clone(),
                });
            }

            ui.separator();

            // 实时立体声 VU 电平表（月蓝 → 紫粉 → 琥珀双声道发光柱）
            draw_stereo_vu_meter(
                ui,
                state.meter_smooth_l,
                state.meter_smooth_r,
                state.meter_peak_l,
                state.meter_peak_r,
            );
        });

        if save_requested {
            if let Some(proj) = state.working_project.as_ref() {
                push_save_action(proj, actions);
            }
        }

        // 底部紧凑提示条（宿主状态提示或本地短提示 3.5s 自动隐去）
        let now = ui.ctx().input(|i| i.time);
        let local_notice = state
            .notice
            .as_ref()
            .filter(|(_, ts)| now - *ts < 3.5)
            .map(|(text, _)| text.as_str());
        if let Some(banner) = ctx.status_banner.or(local_notice) {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("✦ {banner}"))
                        .size(theme::text::MICRO)
                        .color(theme::LAVENDER),
                );
            });
        }
    });

    theme::refract_after(ui, inner.response.rect);
}

/// 醒目流光胶囊按钮：专用于「送入视频 A1 轨」跨工坊联动。
fn glowing_send_video_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::CAPTION),
        if enabled { Color32::WHITE } else { theme::FAINT },
    );
    let desired = vec2((galley.size().x + 28.0).max(114.0), 28.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(desired, sense);
    let hovered = enabled && response.hovered();
    let hov = theme::hover_progress(ui.ctx(), ("midi_send_video_btn", response.id), hovered)
        .clamp(0.0, 1.0);
    let painter = ui.painter();
    let radius_u8 = 14u8;
    let radius = CornerRadius::same(radius_u8);

    if enabled {
        // 柔和外发光晕
        painter.rect_filled(
            rect.expand(2.5),
            CornerRadius::same(16),
            Color32::from_rgba_unmultiplied(154, 146, 255, (38.0 + 34.0 * hov) as u8),
        );
        // 月蓝 → 薰衣草紫胶囊渐变主体
        let left_col = Color32::from_rgb(
            (116.0 + 20.0 * hov) as u8,
            (150.0 + 22.0 * hov) as u8,
            255,
        );
        let right_col = Color32::from_rgb(
            (182.0 + 18.0 * hov) as u8,
            (126.0 + 20.0 * hov) as u8,
            248,
        );
        painter.rect_filled(rect, radius, left_col);
        let steps = 16usize;
        let inner = rect.shrink(1.0);
        let step_w = inner.width() / steps as f32;
        for s in 0..steps {
            let t = (s as f32 + 0.5) / steps as f32;
            let c = Color32::from_rgb(
                (left_col.r() as f32 + (right_col.r() as f32 - left_col.r() as f32) * t) as u8,
                (left_col.g() as f32 + (right_col.g() as f32 - left_col.g() as f32) * t) as u8,
                (left_col.b() as f32 + (right_col.b() as f32 - left_col.b() as f32) * t) as u8,
            );
            let seg = Rect::from_min_max(
                pos2(inner.left() + s as f32 * step_w, inner.top()),
                pos2(inner.left() + (s + 1) as f32 * step_w + 0.5, inner.bottom()),
            );
            let seg_r = if s == 0 {
                CornerRadius {
                    nw: radius_u8.saturating_sub(1),
                    sw: radius_u8.saturating_sub(1),
                    ne: 0,
                    se: 0,
                }
            } else if s + 1 == steps {
                CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: radius_u8.saturating_sub(1),
                    se: radius_u8.saturating_sub(1),
                }
            } else {
                CornerRadius::ZERO
            };
            painter.rect_filled(seg, seg_r, c);
        }

        // 顶部珠光高光线
        painter.line_segment(
            [
                pos2(rect.left() + 12.0, rect.top() + 1.5),
                pos2(rect.right() - 12.0, rect.top() + 1.5),
            ],
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(255, 255, 255, (115.0 + 45.0 * hov) as u8),
            ),
        );
        // 缓慢旋转的边缘流光
        let time = ui.ctx().input(|i| i.time);
        let sheen_angle = ((time * 0.58) % std::f64::consts::TAU) as f32;
        theme::edge_sheen(painter, rect, radius_u8, sheen_angle, 0.55 + 0.45 * hov);
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(244, 240, 255, (148.0 + 60.0 * hov) as u8),
            ),
            StrokeKind::Inside,
        );
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            ui.ctx().request_repaint();
        }
    } else {
        painter.rect_filled(
            rect,
            radius,
            Color32::from_rgba_unmultiplied(38, 36, 76, 145),
        );
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, theme::EDGE),
            StrokeKind::Inside,
        );
    }

    painter.galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        if enabled { Color32::WHITE } else { theme::FAINT },
    );
    response
}

fn compact_tone_button(
    ui: &mut egui::Ui,
    label: &str,
    accent: Color32,
    active: bool,
) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(theme::text::MICRO),
        if active { Color32::WHITE } else { accent },
    );
    let desired = vec2((galley.size().x + 14.0).max(26.0), 22.0);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    let fill = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 165)
    } else if hovered {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 52)
    } else {
        theme::GLASS_LO
    };
    let stroke = if active {
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 230),
        )
    } else {
        Stroke::new(1.0_f32, theme::EDGE)
    };
    painter.rect_filled(rect, CornerRadius::same(6), fill);
    painter.rect_stroke(rect, CornerRadius::same(6), stroke, StrokeKind::Inside);
    painter.galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        if active { Color32::WHITE } else { accent },
    );
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

/// 实时立体声双声道 VU 发光电平表（月蓝 → 紫粉 → 琥珀平滑分段 + 峰值保持亮标）。
fn draw_stereo_vu_meter(
    ui: &mut egui::Ui,
    level_l: f32,
    level_r: f32,
    peak_l: f32,
    peak_r: f32,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(126.0, 28.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        Color32::from_rgba_unmultiplied(14, 13, 36, 200),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, theme::EDGE),
        StrokeKind::Inside,
    );

    const SEGMENTS: usize = 16;
    let bar_left = rect.left() + 18.0;
    let bar_right = rect.right() - 6.0;
    let bar_w = (bar_right - bar_left).max(20.0);
    let seg_gap = 1.5_f32;
    let seg_w = ((bar_w - seg_gap * (SEGMENTS as f32 - 1.0)) / SEGMENTS as f32).max(2.0);

    for (ch_idx, (ch_label, level, peak)) in
        [("L", level_l, peak_l), ("R", level_r, peak_r)].iter().enumerate()
    {
        let y = rect.top() + 5.0 + ch_idx as f32 * 10.5;
        let h = 7.5_f32;
        painter.text(
            pos2(rect.left() + 9.0, y + h * 0.5),
            Align2::CENTER_CENTER,
            *ch_label,
            FontId::proportional(9.5),
            theme::FAINT,
        );

        let lit = (*level * SEGMENTS as f32).clamp(0.0, SEGMENTS as f32);
        let peak_seg = ((*peak * SEGMENTS as f32).ceil() as usize)
            .saturating_sub(1)
            .min(SEGMENTS - 1);

        for s in 0..SEGMENTS {
            let frac = (s as f32 + 0.5) / SEGMENTS as f32;
            let seg_color = vu_gradient_color(frac);
            let x = bar_left + s as f32 * (seg_w + seg_gap);
            let seg_rect = Rect::from_min_size(pos2(x, y), vec2(seg_w, h));
            let active = (s as f32) < lit;
            let is_peak = *peak > 0.03 && s == peak_seg;
            if active {
                painter.rect_filled(seg_rect, CornerRadius::same(2), seg_color);
                // 顶部极细发光芯
                painter.rect_filled(
                    Rect::from_min_size(pos2(x, y + 0.8), vec2(seg_w, 1.5)),
                    CornerRadius::same(1),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 85),
                );
            } else if is_peak {
                painter.rect_filled(
                    seg_rect,
                    CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(
                        seg_color.r(),
                        seg_color.g(),
                        seg_color.b(),
                        215,
                    ),
                );
            } else {
                painter.rect_filled(
                    seg_rect,
                    CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(64, 62, 112, 68),
                );
            }
        }
    }
}

fn vu_gradient_color(t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    // 月光蓝 (#6EA8FF) -> 薰衣草紫粉 (#D48EFF) -> 暖琥珀 (#F5B971)
    if t < 0.6 {
        let u = t / 0.6;
        Color32::from_rgb(
            (110.0 + (212.0 - 110.0) * u) as u8,
            (168.0 + (142.0 - 168.0) * u) as u8,
            255,
        )
    } else {
        let u = (t - 0.6) / 0.4;
        Color32::from_rgb(
            (212.0 + (245.0 - 212.0) * u) as u8,
            (142.0 + (185.0 - 142.0) * u) as u8,
            (255.0 + (113.0 - 255.0) * u) as u8,
        )
    }
}

// ─────────────────────────────── 空工程月光引导面板 ───────────────────────────────

fn draw_empty_studio_state(
    ui: &mut egui::Ui,
    state: &mut MidiStudioState,
    templates: &[MidiTemplateView],
    actions: &mut Vec<MidiStudioAction>,
) {
    theme::glass_card_show(ui, |ui| {
        ui.set_min_height(360.0);
        ui.vertical_centered(|ui| {
            ui.add_space(28.0);
            let (icon_rect, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            theme::sparkle(ui.painter(), icon_rect.center(), 18.0, theme::ACCENT);
            ui.add_space(8.0);
            ui.label(
                RichText::new("开启你的第一首月光原声编曲")
                    .size(theme::text::TITLE)
                    .color(theme::INK),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("支持多轨钢琴卷帘、8 种内置月光合成音色、调式护航，以及一键送入视频工坊 A1 音轨")
                    .size(theme::text::CAPTION)
                    .color(theme::DIM),
            );
            ui.add_space(16.0);

            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - 360.0) * 0.5).max(0.0));
                ui.add(
                    egui::TextEdit::singleline(&mut state.new_project_name)
                        .desired_width(170.0)
                        .hint_text("输入新工程名称"),
                );
                if theme::primary_button(ui, "新建空白工程", true, vec2(118.0, 32.0)).clicked() {
                    let name = if state.new_project_name.trim().is_empty() {
                        "月下新曲".to_owned()
                    } else {
                        state.new_project_name.trim().to_owned()
                    };
                    actions.push(MidiStudioAction::CreateProject {
                        name,
                        bpm: 112.0,
                        template_id: None,
                    });
                }
                if theme::pill_button(ui, "导入 .mid", false, vec2(78.0, 32.0)).clicked() {
                    if let Some(file) = rfd::FileDialog::new()
                        .set_title("选择要导入的 MIDI 文件")
                        .add_filter("MIDI 乐曲文件", &["mid", "midi"])
                        .pick_file()
                    {
                        actions.push(MidiStudioAction::ImportMid { file });
                    }
                }
            });

            ui.add_space(20.0);
            ui.label(
                RichText::new("或直接从 4 套原创月光模板开始")
                    .size(theme::text::CAPTION)
                    .color(theme::LAVENDER),
            );
            ui.add_space(10.0);

            let col_count = templates.len().clamp(1, 4);
            ui.columns(col_count, |cols| {
                for (idx, tpl) in templates.iter().enumerate() {
                    let col_ui = &mut cols[idx % col_count];
                    egui::Frame::new()
                        .fill(theme::GLASS_HI)
                        .corner_radius(CornerRadius::same(12))
                        .stroke(Stroke::new(1.0_f32, theme::EDGE))
                        .inner_margin(Margin::same(14))
                        .show(col_ui, |ui| {
                            ui.set_min_height(156.0);
                            ui.set_width(ui.available_width());
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&tpl.name)
                                        .size(theme::text::SUBTITLE)
                                        .color(theme::INK)
                                        .strong(),
                                );
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{:.0} BPM · {} · {} 轨",
                                        tpl.bpm,
                                        tpl.scale_label,
                                        tpl.track_count
                                    ))
                                    .size(theme::text::MICRO)
                                    .color(theme::ACCENT),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(&tpl.description)
                                        .size(theme::text::MICRO)
                                        .color(theme::FAINT),
                                );
                                ui.add_space(10.0);
                                let btn_w = ui.available_width().max(140.0);
                                if theme::pill_button(ui, "使用此模板生成", true, vec2(btn_w, 28.0))
                                    .clicked()
                                {
                                    actions.push(MidiStudioAction::CreateProject {
                                        name: tpl.name.clone(),
                                        bpm: tpl.bpm,
                                        template_id: Some(tpl.id.clone()),
                                    });
                                }
                            });
                        });
                    col_ui.add_space(8.0);
                }
            });
            ui.add_space(20.0);
        });
    });
}

// ─────────────────────────────── 左侧 240px 多轨轨道区 ───────────────────────────────

fn draw_tracks_sidebar(
    ui: &mut egui::Ui,
    state: &mut MidiStudioState,
    panel_h: f32,
    actions: &mut Vec<MidiStudioAction>,
) {
    let frame = egui::Frame::new()
        .fill(theme::GLASS)
        .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(236, 232, 255, 64),
        ))
        .inner_margin(Margin::same(10));

    let inner = frame.show(ui, |ui| {
        ui.set_min_height((panel_h - 20.0).max(200.0));
        let mut save_requested = false;
        let mut delete_track_id: Option<String> = None;
        let mut preview_after_change: Option<(MidiTrackView, u8)> = None;

        let Some(project) = state.working_project.as_mut() else {
            return;
        };

        let panel_top = ui.cursor().top();
        // 顶部栏：轨道计数 + 「+ 新增轨道」
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("多轨编排 ({})", project.tracks.len()))
                    .size(theme::text::SUBTITLE)
                    .color(theme::INK)
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::pill_button(ui, "+ 新增轨道", true, vec2(84.0, 24.0)).clicked() {
                    let next_idx = project.tracks.len();
                    let next_instrument =
                        MidiInstrumentKind::ALL[next_idx % MidiInstrumentKind::ALL.len()];
                    let next_color = TRACK_PALETTE[next_idx % TRACK_PALETTE.len()].to_owned();
                    let new_id = format!("trk-{}", uuid::Uuid::new_v4().simple());
                    let new_track = MidiTrackView {
                        id: new_id.clone(),
                        name: format!("{} {}", next_instrument.label(), next_idx + 1),
                        instrument: next_instrument,
                        color: next_color,
                        volume: 0.85,
                        pan: 0.0,
                        muted: false,
                        solo: false,
                        notes: Vec::new(),
                    };
                    project.tracks.push(new_track);
                    state.active_track_id = Some(new_id);
                    state.selected_note_id = None;
                    save_requested = true;
                }
            });
        });

        ui.add_space(6.0);

        let header_used = (ui.cursor().top() - panel_top).max(32.0);
        // 底部为两行「幽灵音符」说明文字预留充足高度，避免被面板底边腰斩
        let footer_reserve = 46.0;
        let list_h = (panel_h - 24.0 - header_used - footer_reserve).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("midi_tracks_scroll")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                let total_tracks = project.tracks.len();

                for idx in 0..total_tracks {
                    let track = &mut project.tracks[idx];
                    let is_active = state.active_track_id.as_deref() == Some(track.id.as_str());
                    let accent = parse_hex_color(&track.color, theme::ACCENT);

                    let card_fill = if is_active {
                        Color32::from_rgba_unmultiplied(
                            (accent.r() as u16 / 5 + 26) as u8,
                            (accent.g() as u16 / 5 + 24) as u8,
                            (accent.b() as u16 / 5 + 52) as u8,
                            188,
                        )
                    } else {
                        Color32::from_rgba_unmultiplied(20, 19, 44, 152)
                    };
                    let card_stroke = if is_active {
                        Stroke::new(
                            1.2_f32,
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 210),
                        )
                    } else {
                        Stroke::new(1.0_f32, theme::EDGE)
                    };

                    let card_resp = egui::Frame::new()
                        .fill(card_fill)
                        .corner_radius(CornerRadius::same(11))
                        .stroke(card_stroke)
                        .inner_margin(Margin {
                            left: 10,
                            right: 8,
                            top: 7,
                            bottom: 7,
                        })
                        .show(ui, |ui| {
                            // 第一行：点击切换选中轨 + 可改轨道名 + 音符数徽章
                            ui.horizontal(|ui| {
                                let dot_resp = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::click());
                                ui.painter().circle_filled(
                                    dot_resp.0.center(),
                                    if is_active { 5.0 } else { 3.8 },
                                    accent,
                                );
                                if dot_resp.1.clicked() {
                                    state.active_track_id = Some(track.id.clone());
                                    state.selected_note_id = None;
                                }

                                let name_resp = ui.add(
                                    egui::TextEdit::singleline(&mut track.name)
                                        .desired_width(112.0)
                                        .font(FontId::proportional(theme::text::CAPTION))
                                        .frame(false),
                                );
                                if name_resp.gained_focus() {
                                    state.active_track_id = Some(track.id.clone());
                                }
                                if name_resp.lost_focus() {
                                    if track.name.trim().is_empty() {
                                        track.name = track.instrument.label().to_owned();
                                    }
                                    save_requested = true;
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let badge = format!("{} 音", track.notes.len());
                                        egui::Frame::new()
                                            .fill(Color32::from_rgba_unmultiplied(
                                                accent.r(),
                                                accent.g(),
                                                accent.b(),
                                                46,
                                            ))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::symmetric(5, 2))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(badge)
                                                        .size(10.0)
                                                        .color(theme::INK),
                                                );
                                            });
                                    },
                                );
                            });

                            ui.add_space(4.0);

                            // 第二行：8 选 1 音色下拉 + M / S / 删轨按钮
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                egui::ComboBox::from_id_salt(("midi_track_inst", &track.id))
                                    .width(102.0)
                                    .selected_text(
                                        RichText::new(track.instrument.label())
                                            .size(theme::text::MICRO)
                                            .color(theme::DIM),
                                    )
                                    .show_ui(ui, |ui| {
                                        for inst in MidiInstrumentKind::ALL {
                                            if ui
                                                .selectable_label(
                                                    track.instrument == inst,
                                                    inst.label(),
                                                )
                                                .clicked()
                                                && track.instrument != inst
                                            {
                                                track.instrument = inst;
                                                state.active_track_id = Some(track.id.clone());
                                                preview_after_change =
                                                    Some((track.clone(), inst.audition_pitch()));
                                                save_requested = true;
                                            }
                                        }
                                    });

                                if compact_tone_button(ui, "M", theme::ERR, track.muted)
                                    .on_hover_text("静音此轨道")
                                    .clicked()
                                {
                                    track.muted = !track.muted;
                                    save_requested = true;
                                }
                                if compact_tone_button(ui, "S", theme::WARN, track.solo)
                                    .on_hover_text("独奏此轨道")
                                    .clicked()
                                {
                                    track.solo = !track.solo;
                                    save_requested = true;
                                }
                                if total_tracks > 1
                                    && compact_tone_button(ui, "×", theme::FAINT, false)
                                        .on_hover_text("删除此轨道")
                                        .clicked()
                                {
                                    delete_track_id = Some(track.id.clone());
                                }
                            });

                            ui.add_space(4.0);

                            // 第三行：音量滑块与声像 Pan 滑块
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(
                                    RichText::new("音量")
                                        .size(10.0)
                                        .color(theme::FAINT),
                                )
                                .on_hover_text("轨道输出音量（0% ~ 150%）");
                                ui.spacing_mut().slider_width = 52.0;
                                let vol_resp = ui
                                    .add(
                                        egui::Slider::new(&mut track.volume, 0.0..=1.5)
                                            .show_value(false),
                                    )
                                    .on_hover_text(format!(
                                        "轨道音量：{:.0}%",
                                        track.volume * 100.0
                                    ));
                                if vol_resp.drag_stopped() {
                                    save_requested = true;
                                }

                                ui.label(
                                    RichText::new("声像")
                                        .size(10.0)
                                        .color(theme::FAINT),
                                )
                                .on_hover_text("左右声道声像平衡 Pan（双击滑块居中）");
                                ui.spacing_mut().slider_width = 46.0;
                                let pan_resp = ui
                                    .add(
                                        egui::Slider::new(&mut track.pan, -1.0..=1.0)
                                            .show_value(false),
                                    )
                                    .on_hover_text(format!(
                                        "声像平衡：{:+.2}（双击归中）",
                                        track.pan
                                    ));
                                if pan_resp.drag_stopped() {
                                    save_requested = true;
                                }
                                if pan_resp.double_clicked() {
                                    track.pan = 0.0;
                                    save_requested = true;
                                }
                            });
                        });

                    // 左侧 4px 轨道识别色条（严格内缩在卡片圆角内）
                    let r = card_resp.response.rect;
                    let bar_rect = Rect::from_min_max(
                        pos2(r.left() + 1.5, r.top() + 8.0),
                        pos2(r.left() + 5.0, r.bottom() - 8.0),
                    );
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(2), accent);

                    // 点击卡片区域即可选中当前编辑轨（不覆盖子控件命中，且弹窗展开时不误触）
                    let clicked_card = !ui.memory(|m| m.any_popup_open())
                        && ui.ctx().input(|i| {
                            i.pointer.primary_pressed()
                                && i.pointer.interact_pos().is_some_and(|p| r.contains(p))
                        });
                    if clicked_card && delete_track_id.as_deref() != Some(track.id.as_str()) {
                        if state.active_track_id.as_deref() != Some(track.id.as_str()) {
                            state.active_track_id = Some(track.id.clone());
                            state.selected_note_id = None;
                        }
                    }
                }
            });

        if let Some(del_id) = delete_track_id {
            project.tracks.retain(|t| t.id != del_id);
            if state.active_track_id.as_deref() == Some(del_id.as_str()) {
                state.active_track_id = project.tracks.first().map(|t| t.id.clone());
                state.selected_note_id = None;
            }
            save_requested = true;
        }

        if let Some((track_snap, pitch)) = preview_after_change {
            emit_preview(&track_snap, pitch, 96, 360, actions);
        }

        if save_requested {
            push_save_action(project, actions);
        }

        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new("提示：其余轨道以半透明幽灵音符显示，便于配和声对位")
                    .size(10.5)
                    .color(theme::FAINT),
            )
            .wrap(),
        );
    });

    theme::refract_after(ui, inner.response.rect);
}

// ─────────────────────────────── 60fps 交互式钢琴卷帘 + 力度条 ───────────────────────────────

fn draw_piano_roll_and_velocity(
    ui: &mut egui::Ui,
    state: &mut MidiStudioState,
    ctx: &MidiStudioContext<'_>,
    area_w: f32,
    area_h: f32,
    actions: &mut Vec<MidiStudioAction>,
) {
    let frame = egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(12, 12, 30, 212))
        .corner_radius(CornerRadius::same(theme::RADIUS_CARD))
        .stroke(Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(230, 226, 255, 76),
        ))
        .inner_margin(Margin::same(6));

    let inner = frame.show(ui, |ui| {
        let inner_w = (area_w - 12.0).max(320.0);
        let inner_h = (area_h - 12.0).max(320.0);
        let lane_gap = 4.0_f32;
        let roll_h = (inner_h - RULER_HEIGHT - VELOCITY_LANE_HEIGHT - lane_gap * 2.0).max(180.0);
        let grid_w = (inner_w - PIANO_KEY_WIDTH).max(200.0);

        let (container_rect, _) =
            ui.allocate_exact_size(vec2(inner_w, inner_h), Sense::hover());

        let corner_rect = Rect::from_min_size(
            container_rect.left_top(),
            vec2(PIANO_KEY_WIDTH, RULER_HEIGHT),
        );
        let ruler_rect = Rect::from_min_size(
            pos2(container_rect.left() + PIANO_KEY_WIDTH, container_rect.top()),
            vec2(grid_w, RULER_HEIGHT),
        );
        let keyboard_rect = Rect::from_min_size(
            pos2(container_rect.left(), ruler_rect.bottom() + lane_gap),
            vec2(PIANO_KEY_WIDTH, roll_h),
        );
        let grid_rect = Rect::from_min_size(
            pos2(ruler_rect.left(), keyboard_rect.top()),
            vec2(grid_w, roll_h),
        );
        let vel_header_rect = Rect::from_min_size(
            pos2(container_rect.left(), keyboard_rect.bottom() + lane_gap),
            vec2(PIANO_KEY_WIDTH, VELOCITY_LANE_HEIGHT),
        );
        let vel_rect = Rect::from_min_size(
            pos2(grid_rect.left(), vel_header_rect.top()),
            vec2(grid_w, VELOCITY_LANE_HEIGHT),
        );

        let total_rows = (PIANO_MAX_PITCH - PIANO_MIN_PITCH + 1) as f32;
        let content_h = total_rows * state.row_height;
        let max_scroll_y = (content_h - roll_h).max(0.0);

        // 首次进入自动滚动到中央 C4（60）与高音区最舒适的视口位置
        if !state.initial_scroll_applied {
            let focus_pitch: f32 = 66.0;
            let row_from_top = PIANO_MAX_PITCH as f32 - focus_pitch;
            state.scroll_y_px =
                (row_from_top * state.row_height - roll_h * 0.42).clamp(0.0, max_scroll_y);
            state.initial_scroll_applied = true;
        }
        state.scroll_y_px = state.scroll_y_px.clamp(0.0, max_scroll_y);

        // 滚轮导航：普通滚轮垂直滚音域，Shift+滚轮水平滚时间轴，Ctrl+滚轮锚点缩放
        let pointer_in_roll = ui.ctx().pointer_hover_pos().is_some_and(|p| {
            grid_rect.contains(p)
                || keyboard_rect.contains(p)
                || ruler_rect.contains(p)
                || vel_rect.contains(p)
        });
        if pointer_in_roll {
            let (raw_scroll, smooth_scroll, ctrl, shift, hover_pos) = ui.ctx().input(|i| {
                (
                    i.raw_scroll_delta,
                    i.smooth_scroll_delta,
                    i.modifiers.ctrl || i.modifiers.command,
                    i.modifiers.shift,
                    i.pointer.hover_pos(),
                )
            });
            let scroll = if smooth_scroll.length_sq() > 0.001 {
                smooth_scroll
            } else {
                raw_scroll
            };
            if scroll.length_sq() > 0.001 {
                let ppq = state
                    .working_project
                    .as_ref()
                    .map(|p| p.ppq.max(24))
                    .unwrap_or(MIDI_PPQ) as f32;
                if ctrl && scroll.y.abs() > 0.01 {
                    let old_ppb = state.pixels_per_beat;
                    let factor = if scroll.y > 0.0 { 1.12 } else { 1.0 / 1.12 };
                    let new_ppb = (old_ppb * factor).clamp(28.0, 260.0);
                    if let Some(p) = hover_pos {
                        let rel_x = (p.x - grid_rect.left()).clamp(0.0, grid_rect.width());
                        let anchor_tick = state.scroll_x_ticks + rel_x * ppq / old_ppb;
                        state.pixels_per_beat = new_ppb;
                        state.scroll_x_ticks =
                            (anchor_tick - rel_x * ppq / new_ppb).max(0.0);
                    } else {
                        state.pixels_per_beat = new_ppb;
                    }
                } else if shift || scroll.x.abs() > scroll.y.abs() {
                    let dx = if shift && scroll.y.abs() > scroll.x.abs() {
                        -scroll.y
                    } else {
                        -scroll.x
                    };
                    let delta_ticks = dx * 1.4 * ppq / state.pixels_per_beat.max(1.0);
                    state.scroll_x_ticks = (state.scroll_x_ticks + delta_ticks).max(0.0);
                } else {
                    state.scroll_y_px = (state.scroll_y_px - scroll.y).clamp(0.0, max_scroll_y);
                }
            }
        }

        let Some(project) = state.working_project.as_mut() else {
            return;
        };

        let ppq = project.ppq.max(24);
        let px_per_tick = state.pixels_per_beat / ppq as f32;
        let bar_ticks = ticks_per_bar(project.time_sig_num, project.time_sig_den, ppq);
        let grid_step_ticks = state.quantize.ticks(ppq).max(30);
        let beat_ticks = (bar_ticks / project.time_sig_num.clamp(1, 16) as u32).max(1);

        let tick_to_x = |tick: f32| -> f32 {
            grid_rect.left() + (tick - state.scroll_x_ticks) * px_per_tick
        };
        let x_to_tick = |x: f32| -> u32 {
            ((x - grid_rect.left()) / px_per_tick + state.scroll_x_ticks)
                .max(0.0)
                .round() as u32
        };
        let pitch_to_y = |pitch: u8| -> f32 {
            let row = (PIANO_MAX_PITCH.saturating_sub(pitch.clamp(PIANO_MIN_PITCH, PIANO_MAX_PITCH)))
                as f32;
            grid_rect.top() + row * state.row_height - state.scroll_y_px
        };
        let y_to_pitch = |y: f32| -> u8 {
            let row = ((y - grid_rect.top() + state.scroll_y_px) / state.row_height).floor();
            let p = (PIANO_MAX_PITCH as f32 - row).round();
            p.clamp(PIANO_MIN_PITCH as f32, PIANO_MAX_PITCH as f32) as u8
        };

        let mut save_requested = false;
        let active_track_idx = state
            .active_track_id
            .as_deref()
            .and_then(|tid| project.tracks.iter().position(|t| t.id == tid))
            .or_else(|| (!project.tracks.is_empty()).then_some(0));
        let active_is_drum = active_track_idx
            .and_then(|i| project.tracks.get(i))
            .is_some_and(|t| t.instrument.is_drum());

        // ── 1. 左上角标尺信息块 ──
        let painter = ui.painter();
        painter.rect_filled(
            corner_rect,
            CornerRadius::same(6),
            Color32::from_rgba_unmultiplied(24, 22, 54, 220),
        );
        painter.rect_stroke(
            corner_rect,
            CornerRadius::same(6),
            Stroke::new(1.0_f32, theme::EDGE),
            StrokeKind::Inside,
        );
        painter.text(
            corner_rect.center(),
            Align2::CENTER_CENTER,
            if active_is_drum { "鼓件映射" } else { "音高琴键" },
            FontId::proportional(10.5),
            theme::DIM,
        );

        // ── 2. 顶部时间标尺 + Loop 区间控制 ──
        let ruler_resp = ui.interact(
            ruler_rect,
            ui.make_persistent_id("midi_time_ruler"),
            Sense::click_and_drag(),
        );
        {
            let rp = ui.painter().with_clip_rect(ruler_rect);
            rp.rect_filled(
                ruler_rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(20, 19, 46, 226),
            );

            // 高亮 Loop 区间条
            if project.loop_enabled {
                let lx0 = tick_to_x(project.loop_start_tick as f32).clamp(ruler_rect.left(), ruler_rect.right());
                let lx1 = tick_to_x(project.loop_end_tick as f32).clamp(ruler_rect.left(), ruler_rect.right());
                if lx1 > lx0 + 1.0 {
                    let loop_bar = Rect::from_min_max(
                        pos2(lx0, ruler_rect.top() + 2.0),
                        pos2(lx1, ruler_rect.top() + 10.0),
                    );
                    rp.rect_filled(
                        loop_bar,
                        CornerRadius::same(4),
                        Color32::from_rgba_unmultiplied(142, 166, 255, 165),
                    );
                    rp.line_segment(
                        [
                            pos2(loop_bar.left() + 3.0, loop_bar.top() + 1.0),
                            pos2(loop_bar.right() - 3.0, loop_bar.top() + 1.0),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 165)),
                    );
                    // 左右端点抓手
                    for hx in [lx0, lx1] {
                        rp.circle_filled(
                            pos2(hx, ruler_rect.top() + 6.0),
                            3.5,
                            theme::LAVENDER,
                        );
                    }
                }
            }

            // 小节与拍子刻度
            let visible_start_tick = state.scroll_x_ticks.max(0.0) as u32;
            let visible_end_tick =
                (state.scroll_x_ticks + grid_rect.width() / px_per_tick).ceil() as u32 + bar_ticks;
            let first_beat = (visible_start_tick / beat_ticks) * beat_ticks;
            let mut t = first_beat;
            while t <= visible_end_tick {
                let x = tick_to_x(t as f32);
                if x >= ruler_rect.left() - 2.0 && x <= ruler_rect.right() + 2.0 {
                    let is_bar = t % bar_ticks == 0;
                    if is_bar {
                        let bar_num = t / bar_ticks + 1;
                        rp.line_segment(
                            [pos2(x, ruler_rect.top() + 10.0), pos2(x, ruler_rect.bottom())],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(208, 202, 255, 130)),
                        );
                        rp.text(
                            pos2(x + 4.0, ruler_rect.bottom() - 8.5),
                            Align2::LEFT_CENTER,
                            format!("{bar_num}"),
                            FontId::proportional(11.0),
                            theme::INK,
                        );
                    } else {
                        rp.line_segment(
                            [pos2(x, ruler_rect.bottom() - 6.0), pos2(x, ruler_rect.bottom())],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(166, 162, 214, 72)),
                        );
                    }
                }
                t = t.saturating_add(beat_ticks);
            }
            rp.rect_stroke(
                ruler_rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, theme::EDGE),
                StrokeKind::Inside,
            );
        }

        // 标尺交互：拖拽 Loop 端点或点击/拖拽定位播放头
        if let Some(pos) = ruler_resp.interact_pointer_pos() {
            if ruler_resp.drag_started() && project.loop_enabled && pos.y <= ruler_rect.top() + 13.0 {
                let lx0 = tick_to_x(project.loop_start_tick as f32);
                let lx1 = tick_to_x(project.loop_end_tick as f32);
                if (pos.x - lx0).abs() <= 9.0 {
                    state.loop_drag = Some(LoopHandleDrag::Start);
                } else if (pos.x - lx1).abs() <= 9.0 {
                    state.loop_drag = Some(LoopHandleDrag::End);
                }
            }

            if let Some(handle) = state.loop_drag {
                let snapped = quantize_tick(x_to_tick(pos.x), beat_ticks);
                match handle {
                    LoopHandleDrag::Start => {
                        project.loop_start_tick =
                            snapped.min(project.loop_end_tick.saturating_sub(beat_ticks));
                    }
                    LoopHandleDrag::End => {
                        project.loop_end_tick =
                            snapped.max(project.loop_start_tick.saturating_add(beat_ticks));
                    }
                }
            } else if ruler_resp.clicked() || ruler_resp.dragged() {
                let target_tick = quantize_tick(x_to_tick(pos.x), grid_step_ticks);
                let target_ms = tick_to_ms(target_tick, project.bpm, ppq);
                state.playhead_ms = target_ms;
                if ctx.is_playing && ruler_resp.clicked() {
                    actions.push(MidiStudioAction::RenderAndPlay {
                        project_id: project.id.clone(),
                        start_ms: target_ms,
                        loop_range_ms: loop_range_ms(project),
                    });
                }
            }
        }
        if ruler_resp.drag_stopped() && state.loop_drag.is_some() {
            state.loop_drag = None;
            save_requested = true;
        }
        if ruler_resp.hovered() {
            let near_loop = ruler_resp.hover_pos().is_some_and(|p| {
                project.loop_enabled
                    && p.y <= ruler_rect.top() + 13.0
                    && ((p.x - tick_to_x(project.loop_start_tick as f32)).abs() <= 9.0
                        || (p.x - tick_to_x(project.loop_end_tick as f32)).abs() <= 9.0)
            });
            ui.ctx().set_cursor_icon(if near_loop {
                CursorIcon::ResizeHorizontal
            } else {
                CursorIcon::PointingHand
            });
        }

        // ── 3. 左侧 62px 竖向交互式钢琴键盘（支持点击/滑扫实时发声 + 鼓件中文名） ──
        let kb_resp = ui.interact(
            keyboard_rect,
            ui.make_persistent_id("midi_piano_keyboard"),
            Sense::click_and_drag(),
        );
        if kb_resp.is_pointer_button_down_on() || kb_resp.clicked() {
            if let Some(pos) = kb_resp.interact_pointer_pos() {
                let pitch = y_to_pitch(pos.y);
                if state.keyboard_pressed_pitch != Some(pitch) {
                    state.keyboard_pressed_pitch = Some(pitch);
                    if let Some(track) = active_track_idx.and_then(|i| project.tracks.get(i)) {
                        emit_preview(track, pitch, 102, 360, actions);
                    }
                }
            }
        } else if !ui.ctx().input(|i| i.pointer.primary_down()) {
            state.keyboard_pressed_pitch = None;
        }
        if kb_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        {
            let kp = ui.painter().with_clip_rect(keyboard_rect);
            kp.rect_filled(
                keyboard_rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(18, 17, 40, 235),
            );
            for pitch in PIANO_MIN_PITCH..=PIANO_MAX_PITCH {
                let y = pitch_to_y(pitch);
                if y + state.row_height < keyboard_rect.top() || y > keyboard_rect.bottom() {
                    continue;
                }
                let row_rect = Rect::from_min_size(
                    pos2(keyboard_rect.left(), y),
                    vec2(keyboard_rect.width(), state.row_height),
                );
                let black = is_black_key(pitch);
                let pressed = state.keyboard_pressed_pitch == Some(pitch);
                let in_scale = is_in_scale(pitch, project.scale_root, project.scale_kind);

                if active_is_drum {
                    let drum_name = drum_kit_label(pitch);
                    let fill = if pressed {
                        theme::ACCENT
                    } else if drum_name.is_some() {
                        Color32::from_rgba_unmultiplied(46, 42, 92, 235)
                    } else {
                        Color32::from_rgba_unmultiplied(20, 19, 44, 215)
                    };
                    kp.rect_filled(row_rect.shrink2(vec2(1.0, 0.5)), CornerRadius::same(3), fill);
                    if let Some(lbl) = drum_name {
                        kp.circle_filled(
                            pos2(row_rect.left() + 5.5, row_rect.center().y),
                            2.4,
                            theme::WARN,
                        );
                        kp.text(
                            pos2(row_rect.left() + 10.5, row_rect.center().y),
                            Align2::LEFT_CENTER,
                            lbl,
                            FontId::proportional(9.5),
                            if pressed { Color32::WHITE } else { theme::INK },
                        );
                    } else if pitch % 12 == 0 {
                        kp.text(
                            pos2(row_rect.right() - 5.0, row_rect.center().y),
                            Align2::RIGHT_CENTER,
                            midi_pitch_name(pitch),
                            FontId::proportional(9.5),
                            theme::FAINT,
                        );
                    }
                } else {
                    let base_fill = if pressed {
                        theme::ACCENT
                    } else if black {
                        Color32::from_rgb(24, 23, 52)
                    } else if in_scale && project.scale_kind != MidiScaleKind::Chromatic {
                        Color32::from_rgb(228, 226, 246)
                    } else {
                        Color32::from_rgb(198, 196, 222)
                    };
                    kp.rect_filled(row_rect, CornerRadius::ZERO, base_fill);
                    if black {
                        let key_body = Rect::from_min_max(
                            pos2(row_rect.left(), row_rect.top() + 1.0),
                            pos2(row_rect.right() - 12.0, row_rect.bottom() - 1.0),
                        );
                        kp.rect_filled(
                            key_body,
                            CornerRadius {
                                nw: 0,
                                sw: 0,
                                ne: 3,
                                se: 3,
                            },
                            if pressed {
                                theme::VIOLET
                            } else {
                                Color32::from_rgb(14, 14, 34)
                            },
                        );
                    } else {
                        kp.line_segment(
                            [row_rect.left_bottom(), row_rect.right_bottom()],
                            Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(110, 108, 148, 110),
                            ),
                        );
                    }
                    // 调内小月光圆点指示
                    if project.scale_kind != MidiScaleKind::Chromatic && in_scale {
                        kp.circle_filled(
                            pos2(row_rect.left() + 5.0, row_rect.center().y),
                            2.2,
                            if pitch % 12 == project.scale_root % 12 {
                                theme::LAVENDER
                            } else {
                                theme::ACCENT
                            },
                        );
                    }
                    // 标记每个八度的 C 音（高亮中央 C4）
                    if pitch % 12 == 0 {
                        let c_color = if pressed {
                            Color32::WHITE
                        } else if pitch == 60 {
                            Color32::from_rgb(76, 86, 206)
                        } else {
                            Color32::from_rgb(56, 56, 92)
                        };
                        kp.text(
                            pos2(row_rect.right() - 4.0, row_rect.center().y),
                            Align2::RIGHT_CENTER,
                            midi_pitch_name(pitch),
                            FontId::proportional(10.0),
                            c_color,
                        );
                    }
                }
            }
            kp.rect_stroke(
                keyboard_rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, theme::EDGE),
                StrokeKind::Inside,
            );
        }

        // ── 4. 中央 60fps 钢琴卷帘网格与鼠标编曲引擎 ──
        let grid_resp = ui.interact(
            grid_rect,
            ui.make_persistent_id("midi_piano_roll_grid"),
            Sense::click_and_drag(),
        );

        // 先处理鼠标命中检测与拖拽状态机（操作直接反映在当帧绘制上，实现 0 延迟 60fps！）
        if let Some(t_idx) = active_track_idx {
            let hover_pos = grid_resp.hover_pos();

            // 右键单击删除命中的音符
            if grid_resp.secondary_clicked() {
                if let Some(pos) = grid_resp.interact_pointer_pos() {
                    if let Some((hit_id, _)) = hit_test_note(
                        &project.tracks[t_idx].notes,
                        pos,
                        &tick_to_x,
                        &pitch_to_y,
                        state.row_height,
                    ) {
                        project.tracks[t_idx].notes.retain(|n| n.id != hit_id);
                        if state.selected_note_id.as_deref() == Some(hit_id.as_str()) {
                            state.selected_note_id = None;
                        }
                        save_requested = true;
                    }
                }
            }

            // 左键按下开始：拉伸边缘 / 移动主体 / 空白新建音符（弹窗展开时不误画音符）
            let primary_just_pressed = !ui.memory(|m| m.any_popup_open())
                && grid_resp.hovered()
                && ui.ctx().input(|i| i.pointer.primary_pressed());
            if primary_just_pressed {
                if let Some(pos) = ui.ctx().pointer_interact_pos() {
                    if let Some((hit_id, on_right_edge)) = hit_test_note(
                        &project.tracks[t_idx].notes,
                        pos,
                        &tick_to_x,
                        &pitch_to_y,
                        state.row_height,
                    ) {
                        state.selected_note_id = Some(hit_id.clone());
                        if let Some(note) = project.tracks[t_idx]
                            .notes
                            .iter()
                            .find(|n| n.id == hit_id)
                        {
                            if on_right_edge {
                                state.roll_drag = Some(RollDrag::ResizeNote {
                                    note_id: hit_id,
                                    orig_duration_tick: note.duration_tick,
                                    changed: false,
                                });
                            } else {
                                let ptr_tick = x_to_tick(pos.x) as i64;
                                let preview_pitch = note.pitch;
                                let preview_vel = note.velocity;
                                state.roll_drag = Some(RollDrag::MoveNote {
                                    note_id: hit_id,
                                    orig_start_tick: note.start_tick,
                                    orig_pitch: note.pitch,
                                    grab_offset_ticks: ptr_tick - note.start_tick as i64,
                                    last_preview_pitch: preview_pitch,
                                    moved: false,
                                });
                                emit_preview(
                                    &project.tracks[t_idx],
                                    preview_pitch,
                                    preview_vel,
                                    260,
                                    actions,
                                );
                            }
                        }
                    } else {
                        // 空白处单击/拖画：按量化网格立即新建音符并实时试听发声！
                        let raw_pitch = y_to_pitch(pos.y);
                        let pitch = if state.snap_to_scale
                            && !project.tracks[t_idx].instrument.is_drum()
                        {
                            snap_pitch_to_scale(raw_pitch, project.scale_root, project.scale_kind)
                        } else {
                            raw_pitch
                        };
                        let start_tick = quantize_floor_tick(x_to_tick(pos.x), grid_step_ticks);
                        let new_id = format!("n-{}", uuid::Uuid::new_v4().simple());
                        let new_note = MidiNoteView {
                            id: new_id.clone(),
                            pitch,
                            start_tick,
                            duration_tick: grid_step_ticks.max(60),
                            velocity: 100,
                        };
                        project.tracks[t_idx].notes.push(new_note);
                        state.selected_note_id = Some(new_id.clone());
                        emit_preview(&project.tracks[t_idx], pitch, 100, 320, actions);
                        state.roll_drag = Some(RollDrag::DrawNote {
                            note_id: new_id,
                            anchor_tick: start_tick,
                        });
                    }
                }
            }

            // 左键持续拖拽中
            if ui.ctx().input(|i| i.pointer.primary_down()) {
                if let Some(pos) = ui.ctx().pointer_interact_pos() {
                    let mut preview_pitch_change: Option<(u8, u8)> = None;
                    if let Some(drag) = state.roll_drag.as_mut() {
                        match drag {
                            RollDrag::DrawNote {
                                note_id,
                                anchor_tick,
                            } => {
                                let cur_tick = quantize_tick(x_to_tick(pos.x), grid_step_ticks);
                                let end_tick = cur_tick.max(anchor_tick.saturating_add(grid_step_ticks));
                                if let Some(note) = project.tracks[t_idx]
                                    .notes
                                    .iter_mut()
                                    .find(|n| n.id == *note_id)
                                {
                                    note.duration_tick =
                                        end_tick.saturating_sub(*anchor_tick).max(grid_step_ticks);
                                }
                            }
                            RollDrag::MoveNote {
                                note_id,
                                orig_start_tick,
                                orig_pitch,
                                grab_offset_ticks,
                                last_preview_pitch,
                                moved,
                            } => {
                                let target_raw = (x_to_tick(pos.x) as i64 - *grab_offset_ticks).max(0) as u32;
                                let snapped_start = quantize_tick(target_raw, grid_step_ticks);
                                let raw_pitch = y_to_pitch(pos.y);
                                let next_pitch = if state.snap_to_scale
                                    && !project.tracks[t_idx].instrument.is_drum()
                                {
                                    snap_pitch_to_scale(
                                        raw_pitch,
                                        project.scale_root,
                                        project.scale_kind,
                                    )
                                } else {
                                    raw_pitch
                                };
                                if let Some(note) = project.tracks[t_idx]
                                    .notes
                                    .iter_mut()
                                    .find(|n| n.id == *note_id)
                                {
                                    if note.start_tick != snapped_start || note.pitch != next_pitch {
                                        note.start_tick = snapped_start;
                                        note.pitch = next_pitch;
                                        *moved = snapped_start != *orig_start_tick
                                            || next_pitch != *orig_pitch;
                                        if next_pitch != *last_preview_pitch {
                                            *last_preview_pitch = next_pitch;
                                            preview_pitch_change = Some((next_pitch, note.velocity));
                                        }
                                    }
                                }
                            }
                            RollDrag::ResizeNote {
                                note_id,
                                orig_duration_tick,
                                changed,
                            } => {
                                let cur_tick = quantize_tick(x_to_tick(pos.x), grid_step_ticks);
                                if let Some(note) = project.tracks[t_idx]
                                    .notes
                                    .iter_mut()
                                    .find(|n| n.id == *note_id)
                                {
                                    let min_dur = (grid_step_ticks / 2).max(60);
                                    let next_dur =
                                        cur_tick.saturating_sub(note.start_tick).max(min_dur);
                                    if note.duration_tick != next_dur {
                                        note.duration_tick = next_dur;
                                        *changed = next_dur != *orig_duration_tick;
                                    }
                                }
                            }
                        }
                    }
                    if let Some((pitch, velocity)) = preview_pitch_change {
                        emit_preview(&project.tracks[t_idx], pitch, velocity, 260, actions);
                    }
                }
            } else if let Some(finished_drag) = state.roll_drag.take() {
                // 松手一次性提交 SaveProject，绝不每帧轰炸后端
                let should_save = match finished_drag {
                    RollDrag::DrawNote { .. } => true,
                    RollDrag::MoveNote { moved, .. } => moved,
                    RollDrag::ResizeNote { changed, .. } => changed,
                };
                if should_save {
                    save_requested = true;
                }
            }

            // 鼠标悬停光标精确反馈（右边缘 7px 显示 ResizeHorizontal）
            if let Some(drag) = state.roll_drag.as_ref() {
                let cursor = match drag {
                    RollDrag::ResizeNote { .. } | RollDrag::DrawNote { .. } => {
                        CursorIcon::ResizeHorizontal
                    }
                    RollDrag::MoveNote { .. } => CursorIcon::Grabbing,
                };
                ui.ctx().set_cursor_icon(cursor);
            } else if let Some(pos) = hover_pos {
                if let Some((_, on_edge)) = hit_test_note(
                    &project.tracks[t_idx].notes,
                    pos,
                    &tick_to_x,
                    &pitch_to_y,
                    state.row_height,
                ) {
                    ui.ctx().set_cursor_icon(if on_edge {
                        CursorIcon::ResizeHorizontal
                    } else {
                        CursorIcon::Grab
                    });
                } else {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
            }
        }

        // ── 绘制钢琴卷帘背景网格、调内亮带、幽灵音符与当前轨道音符 ──
        {
            let gp = ui.painter().with_clip_rect(grid_rect);
            gp.rect_filled(
                grid_rect,
                CornerRadius::same(6),
                Color32::from_rgb(13, 13, 30),
            );

            // 水平音高行带：调内音阶行微弱月光亮带，调外行稍暗
            for pitch in PIANO_MIN_PITCH..=PIANO_MAX_PITCH {
                let y = pitch_to_y(pitch);
                if y + state.row_height < grid_rect.top() || y > grid_rect.bottom() {
                    continue;
                }
                let row_rect = Rect::from_min_size(
                    pos2(grid_rect.left(), y),
                    vec2(grid_rect.width(), state.row_height),
                );
                let in_scale = is_in_scale(pitch, project.scale_root, project.scale_kind);
                let black = is_black_key(pitch);
                let row_fill = if active_is_drum {
                    if drum_kit_label(pitch).is_some() {
                        Color32::from_rgba_unmultiplied(156, 174, 255, 22)
                    } else {
                        Color32::from_rgba_unmultiplied(10, 10, 24, 34)
                    }
                } else if project.scale_kind != MidiScaleKind::Chromatic {
                    if pitch % 12 == project.scale_root % 12 {
                        Color32::from_rgba_unmultiplied(156, 170, 255, 32)
                    } else if in_scale {
                        Color32::from_rgba_unmultiplied(142, 166, 255, 16)
                    } else {
                        Color32::from_rgba_unmultiplied(6, 6, 18, 92)
                    }
                } else if black {
                    Color32::from_rgba_unmultiplied(8, 8, 22, 72)
                } else {
                    Color32::from_rgba_unmultiplied(148, 160, 232, 9)
                };
                gp.rect_filled(row_rect, CornerRadius::ZERO, row_fill);

                // 行底分隔线（C 音八度底边加亮）
                let line_col = if pitch % 12 == 0 {
                    Color32::from_rgba_unmultiplied(186, 182, 248, 62)
                } else {
                    Color32::from_rgba_unmultiplied(130, 132, 188, 22)
                };
                gp.line_segment(
                    [row_rect.left_bottom(), row_rect.right_bottom()],
                    Stroke::new(1.0_f32, line_col),
                );
            }

            // 垂直时间网格线（小节线高亮 + 拍线 + 量化细线）
            let visible_start_tick = state.scroll_x_ticks.max(0.0) as u32;
            let visible_end_tick =
                (state.scroll_x_ticks + grid_rect.width() / px_per_tick).ceil() as u32
                    + grid_step_ticks;
            let first_grid = (visible_start_tick / grid_step_ticks) * grid_step_ticks;
            let mut t = first_grid;
            while t <= visible_end_tick {
                let x = tick_to_x(t as f32);
                if x >= grid_rect.left() - 1.0 && x <= grid_rect.right() + 1.0 {
                    let (w, col) = if t % bar_ticks == 0 {
                        (
                            1.2_f32,
                            Color32::from_rgba_unmultiplied(214, 206, 255, 96),
                        )
                    } else if t % beat_ticks == 0 {
                        (
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(166, 168, 232, 46),
                        )
                    } else {
                        (
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(132, 136, 198, 20),
                        )
                    };
                    gp.line_segment([pos2(x, grid_rect.top()), pos2(x, grid_rect.bottom())], Stroke::new(w, col));
                }
                t = t.saturating_add(grid_step_ticks);
            }

            // Loop 区间视觉边界与区外柔暗遮罩
            if project.loop_enabled {
                let lx0 = tick_to_x(project.loop_start_tick as f32);
                let lx1 = tick_to_x(project.loop_end_tick as f32);
                if lx0 > grid_rect.left() {
                    gp.rect_filled(
                        Rect::from_min_max(
                            grid_rect.left_top(),
                            pos2(lx0.min(grid_rect.right()), grid_rect.bottom()),
                        ),
                        CornerRadius::ZERO,
                        Color32::from_rgba_unmultiplied(6, 6, 18, 66),
                    );
                }
                if lx1 < grid_rect.right() {
                    gp.rect_filled(
                        Rect::from_min_max(
                            pos2(lx1.max(grid_rect.left()), grid_rect.top()),
                            grid_rect.right_bottom(),
                        ),
                        CornerRadius::ZERO,
                        Color32::from_rgba_unmultiplied(6, 6, 18, 66),
                    );
                }
                for lx in [lx0, lx1] {
                    if lx >= grid_rect.left() && lx <= grid_rect.right() {
                        gp.line_segment(
                            [pos2(lx, grid_rect.top()), pos2(lx, grid_rect.bottom())],
                            Stroke::new(
                                1.2_f32,
                                Color32::from_rgba_unmultiplied(166, 178, 255, 145),
                            ),
                        );
                    }
                }
            }

            // 幽灵音符（Ghost Notes）：绘制所有非当前轨道的半透明柔和轮廓
            for (idx, track) in project.tracks.iter().enumerate() {
                if Some(idx) == active_track_idx {
                    continue;
                }
                let base_col = parse_hex_color(&track.color, theme::LAVENDER);
                let fill_alpha = if track.muted { 24u8 } else { 48u8 };
                let stroke_alpha = if track.muted { 48u8 } else { 96u8 };
                for note in &track.notes {
                    let nr = note_rect(note, &tick_to_x, &pitch_to_y, state.row_height);
                    if nr.right() < grid_rect.left()
                        || nr.left() > grid_rect.right()
                        || nr.bottom() < grid_rect.top()
                        || nr.top() > grid_rect.bottom()
                    {
                        continue;
                    }
                    gp.rect_filled(
                        nr,
                        CornerRadius::same(4),
                        Color32::from_rgba_unmultiplied(
                            base_col.r(),
                            base_col.g(),
                            base_col.b(),
                            fill_alpha,
                        ),
                    );
                    gp.rect_stroke(
                        nr,
                        CornerRadius::same(4),
                        Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(
                                base_col.r(),
                                base_col.g(),
                                base_col.b(),
                                stroke_alpha,
                            ),
                        ),
                        StrokeKind::Inside,
                    );
                }
            }

            // 当前激活轨道音符：立体月光圆角条 + 顶部微高光 + 力度明度反馈 + 音名标签
            if let Some(track) = active_track_idx.and_then(|i| project.tracks.get(i)) {
                let base_col = parse_hex_color(&track.color, theme::ACCENT);
                for note in &track.notes {
                    let nr = note_rect(note, &tick_to_x, &pitch_to_y, state.row_height);
                    if nr.right() < grid_rect.left()
                        || nr.left() > grid_rect.right()
                        || nr.bottom() < grid_rect.top()
                        || nr.top() > grid_rect.bottom()
                    {
                        continue;
                    }
                    let selected = state.selected_note_id.as_deref() == Some(note.id.as_str());
                    let vel_ratio = (note.velocity as f32 / 127.0).clamp(0.18, 1.0);
                    let boost = 0.45 + 0.55 * vel_ratio;
                    let fill = Color32::from_rgba_unmultiplied(
                        ((base_col.r() as f32 * boost).min(255.0)) as u8,
                        ((base_col.g() as f32 * boost).min(255.0)) as u8,
                        ((base_col.b() as f32 * boost).min(255.0)) as u8,
                        (165.0 + 82.0 * vel_ratio) as u8,
                    );

                    if selected {
                        gp.rect_filled(
                            nr.expand(1.5),
                            CornerRadius::same(5),
                            Color32::from_rgba_unmultiplied(235, 224, 255, 68),
                        );
                    }
                    gp.rect_filled(nr, CornerRadius::same(4), fill);

                    // 顶部 1px 珠光微高光
                    if nr.width() > 6.0 {
                        gp.line_segment(
                            [
                                pos2(nr.left() + 3.0, nr.top() + 1.0),
                                pos2(nr.right() - 3.0, nr.top() + 1.0),
                            ],
                            Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                            ),
                        );
                    }

                    // 选中态亮白描边 / 普通态精致细边
                    let border = if selected {
                        Stroke::new(1.5_f32, Color32::from_rgb(248, 244, 255))
                    } else {
                        Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(240, 236, 255, 128),
                        )
                    };
                    gp.rect_stroke(nr, CornerRadius::same(4), border, StrokeKind::Inside);

                    // 右侧拉伸手柄微纹
                    if nr.width() > 14.0 {
                        let gx = nr.right() - 3.5;
                        gp.line_segment(
                            [pos2(gx, nr.top() + 3.5), pos2(gx, nr.bottom() - 3.5)],
                            Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 92),
                            ),
                        );
                    }

                    // 音名/鼓件短名标签
                    if nr.width() >= 24.0 {
                        let note_label = if track.instrument.is_drum() {
                            drum_kit_short_label(note.pitch)
                                .map(str::to_owned)
                                .unwrap_or_else(|| midi_pitch_name(note.pitch))
                        } else {
                            midi_pitch_name(note.pitch)
                        };
                        let label_clip = gp.with_clip_rect(nr.shrink2(vec2(3.0, 0.0)));
                        label_clip.text(
                            pos2(nr.left() + 4.0, nr.center().y),
                            Align2::LEFT_CENTER,
                            note_label,
                            FontId::proportional(10.0),
                            Color32::from_rgb(248, 246, 255),
                        );
                    }
                }
            }

            gp.rect_stroke(
                grid_rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, theme::EDGE),
                StrokeKind::Inside,
            );
        }

        // ── 5. 底部 76px 力度编辑条（Velocity Lane，与主网格严格水平对齐） ──
        let selected_velocity = active_track_idx
            .and_then(|i| project.tracks.get(i))
            .and_then(|t| {
                state
                    .selected_note_id
                    .as_deref()
                    .and_then(|nid| t.notes.iter().find(|n| n.id == nid))
            })
            .map(|n| n.velocity);

        // 左侧 62px 力度标头
        {
            let vp = ui.painter().with_clip_rect(vel_header_rect);
            vp.rect_filled(
                vel_header_rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(18, 17, 42, 224),
            );
            vp.rect_stroke(
                vel_header_rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, theme::EDGE),
                StrokeKind::Inside,
            );
            vp.text(
                pos2(vel_header_rect.center().x, vel_header_rect.top() + 24.0),
                Align2::CENTER_CENTER,
                "演奏力度",
                FontId::proportional(10.5),
                theme::DIM,
            );
            let v_str = selected_velocity
                .map(|v| format!("V: {v}"))
                .unwrap_or_else(|| "拖画渐强".to_owned());
            vp.text(
                pos2(vel_header_rect.center().x, vel_header_rect.top() + 46.0),
                Align2::CENTER_CENTER,
                v_str,
                FontId::proportional(10.0),
                theme::LAVENDER,
            );
        }

        // 力度编辑区交互：点击或按住水平扫拖画出平滑渐强/渐弱曲线
        let vel_resp = ui.interact(
            vel_rect,
            ui.make_persistent_id("midi_velocity_lane"),
            Sense::click_and_drag(),
        );
        if vel_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
        if let Some(t_idx) = active_track_idx {
            let vel_active = !ui.memory(|m| m.any_popup_open())
                && (vel_resp.is_pointer_button_down_on() || vel_resp.dragged() || vel_resp.clicked());
            if vel_active {
                if let Some(pos) = vel_resp.interact_pointer_pos() {
                    state.velocity_dragging = true;
                    let top_pad = 8.0_f32;
                    let bot_pad = 6.0_f32;
                    let usable_h = (vel_rect.height() - top_pad - bot_pad).max(10.0);
                    let ratio =
                        (1.0 - (pos.y - (vel_rect.top() + top_pad)) / usable_h).clamp(0.01, 1.0);
                    let target_vel = (ratio * 127.0).round().clamp(1.0, 127.0) as u8;
                    for note in &mut project.tracks[t_idx].notes {
                        let nx = tick_to_x(note.start_tick as f32);
                        let nx_end = tick_to_x(
                            note.start_tick.saturating_add(note.duration_tick) as f32,
                        );
                        let hit = (pos.x - nx).abs() <= 11.0
                            || (pos.x >= nx - 4.0 && pos.x <= nx_end.min(nx + 28.0));
                        if hit && note.velocity != target_vel {
                            note.velocity = target_vel;
                            state.selected_note_id = Some(note.id.clone());
                            state.velocity_dirty = true;
                        }
                    }
                }
            }
            if !ui.ctx().input(|i| i.pointer.primary_down()) && state.velocity_dragging {
                state.velocity_dragging = false;
                if state.velocity_dirty {
                    state.velocity_dirty = false;
                    save_requested = true;
                }
            }
        }

        // 绘制力度柱状棒槌条
        {
            let vp = ui.painter().with_clip_rect(vel_rect);
            vp.rect_filled(
                vel_rect,
                CornerRadius::same(6),
                Color32::from_rgb(13, 13, 30),
            );
            // 25% / 50% / 75% 参考横线
            for frac in [0.25_f32, 0.5_f32, 0.75_f32] {
                let y = vel_rect.bottom() - 6.0 - (vel_rect.height() - 14.0) * frac;
                vp.line_segment(
                    [pos2(vel_rect.left(), y), pos2(vel_rect.right(), y)],
                    Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(150, 152, 210, 28),
                    ),
                );
            }
            // 与主网格完全对齐的小节竖线
            let visible_start_tick = state.scroll_x_ticks.max(0.0) as u32;
            let visible_end_tick =
                (state.scroll_x_ticks + vel_rect.width() / px_per_tick).ceil() as u32 + bar_ticks;
            let first_bar = (visible_start_tick / bar_ticks) * bar_ticks;
            let mut bt = first_bar;
            while bt <= visible_end_tick {
                let x = tick_to_x(bt as f32);
                if x >= vel_rect.left() && x <= vel_rect.right() {
                    vp.line_segment(
                        [pos2(x, vel_rect.top()), pos2(x, vel_rect.bottom())],
                        Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(186, 182, 240, 48),
                        ),
                    );
                }
                bt = bt.saturating_add(bar_ticks);
            }

            if let Some(track) = active_track_idx.and_then(|i| project.tracks.get(i)) {
                let base_col = parse_hex_color(&track.color, theme::ACCENT);
                let top_pad = 8.0_f32;
                let bot_y = vel_rect.bottom() - 6.0;
                let usable_h = (vel_rect.height() - top_pad - 6.0).max(10.0);
                for note in &track.notes {
                    let x = tick_to_x(note.start_tick as f32);
                    if x < vel_rect.left() - 6.0 || x > vel_rect.right() + 6.0 {
                        continue;
                    }
                    let selected = state.selected_note_id.as_deref() == Some(note.id.as_str());
                    let ratio = (note.velocity as f32 / 127.0).clamp(0.02, 1.0);
                    let top_y = bot_y - usable_h * ratio;
                    let stem_col = if selected {
                        Color32::from_rgb(246, 238, 255)
                    } else {
                        Color32::from_rgba_unmultiplied(
                            base_col.r(),
                            base_col.g(),
                            base_col.b(),
                            (130.0 + 115.0 * ratio) as u8,
                        )
                    };
                    // 垂直发光柱杆
                    vp.line_segment(
                        [pos2(x, bot_y), pos2(x, top_y)],
                        Stroke::new(if selected { 3.2_f32 } else { 2.4_f32 }, stem_col),
                    );
                    // 棒槌圆头
                    vp.circle_filled(
                        pos2(x, top_y),
                        if selected { 4.8 } else { 3.8 },
                        if selected { Color32::WHITE } else { base_col },
                    );
                }
            }
            vp.rect_stroke(
                vel_rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, theme::EDGE),
                StrokeKind::Inside,
            );
        }

        // ── 6. 粉色发光播放头竖线（贯通标尺、钢琴卷帘主网格与力度条） ──
        let playhead_ms = if ctx.is_playing {
            ctx.playback_ms
        } else {
            state.playhead_ms
        };
        let playhead_tick = ms_to_tick(playhead_ms, project.bpm, ppq) as f32;
        let px = tick_to_x(playhead_tick);
        if px >= ruler_rect.left() && px <= ruler_rect.right() {
            let ph_clip = ui.painter().with_clip_rect(Rect::from_min_max(
                ruler_rect.left_top(),
                vel_rect.right_bottom(),
            ));
            // 柔和霓虹粉发光晕
            ph_clip.line_segment(
                [pos2(px, ruler_rect.top()), pos2(px, vel_rect.bottom())],
                Stroke::new(
                    6.0_f32,
                    Color32::from_rgba_unmultiplied(255, 118, 186, 46),
                ),
            );
            // 清晰粉色核心指针线
            ph_clip.line_segment(
                [pos2(px, ruler_rect.top() + 5.0), pos2(px, vel_rect.bottom())],
                Stroke::new(1.8_f32, Color32::from_rgb(255, 134, 198)),
            );
            // 顶部小菱形指示帽
            let cap = vec![
                pos2(px, ruler_rect.top() + 2.0),
                pos2(px + 5.5, ruler_rect.top() + 7.5),
                pos2(px, ruler_rect.top() + 13.0),
                pos2(px - 5.5, ruler_rect.top() + 7.5),
            ];
            ph_clip.add(egui::Shape::convex_polygon(
                cap,
                Color32::from_rgb(255, 152, 208),
                Stroke::new(1.0_f32, Color32::WHITE),
            ));
        }

        if save_requested {
            push_save_action(project, actions);
        }
    });

    theme::refract_after(ui, inner.response.rect);
}

fn note_rect(
    note: &MidiNoteView,
    tick_to_x: &impl Fn(f32) -> f32,
    pitch_to_y: &impl Fn(u8) -> f32,
    row_height: f32,
) -> Rect {
    let x0 = tick_to_x(note.start_tick as f32);
    let x1 = tick_to_x(note.start_tick.saturating_add(note.duration_tick) as f32).max(x0 + 8.0);
    let y0 = pitch_to_y(note.pitch) + 1.0;
    let y1 = y0 + (row_height - 2.0).max(6.0);
    Rect::from_min_max(pos2(x0, y0), pos2(x1, y1))
}

/// 命中测试：返回 `(note_id, is_right_resize_edge)`，逆序遍历确保最上层绘制音符优先命中。
fn hit_test_note(
    notes: &[MidiNoteView],
    pos: Pos2,
    tick_to_x: &impl Fn(f32) -> f32,
    pitch_to_y: &impl Fn(u8) -> f32,
    row_height: f32,
) -> Option<(String, bool)> {
    for note in notes.iter().rev() {
        let nr = note_rect(note, tick_to_x, pitch_to_y, row_height);
        if nr.expand2(vec2(1.5, 0.5)).contains(pos) {
            let on_right_edge = nr.width() >= 12.0 && pos.x >= nr.right() - NOTE_RESIZE_EDGE_PX;
            return Some((note.id.clone(), on_right_edge));
        }
    }
    None
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_projects_json_and_round_trips_update_payload() {
        let raw = json!({
            "status": "ok",
            "data": {
                "projects": [
                    {
                        "id": "midi-001",
                        "name": "月影夜曲",
                        "updatedAt": "2026-12-03T12:00:00Z",
                        "bpm": 108.0,
                        "ppq": 480,
                        "timeSigNum": 3,
                        "timeSigDen": 4,
                        "scaleRoot": 2,
                        "scaleKind": "minor",
                        "loopEnabled": true,
                        "loopStartTick": 0,
                        "loopEndTick": 5760,
                        "undoCount": 4,
                        "redoCount": 1,
                        "tracks": [
                            {
                                "id": "t1",
                                "name": "主旋律钢琴",
                                "instrument": "moonlight_piano",
                                "colorHex": "#8EA6FF",
                                "volume": 0.9,
                                "pan": -0.15,
                                "muted": false,
                                "solo": true,
                                "notes": [
                                    {
                                        "id": "n1",
                                        "pitch": 62,
                                        "startTick": 480,
                                        "durationTick": 240,
                                        "velocity": 104
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        });

        let projects = parse_midi_projects_json(&raw);
        assert_eq!(projects.len(), 1);
        let p = &projects[0];
        assert_eq!(p.id, "midi-001");
        assert_eq!(p.name, "月影夜曲");
        assert_eq!(p.bpm, 108.0);
        assert_eq!(p.time_sig_num, 3);
        assert_eq!(p.time_sig_den, 4);
        assert_eq!(p.scale_root, 2);
        assert_eq!(p.scale_kind, MidiScaleKind::Minor);
        assert!(p.loop_enabled);
        assert!(p.can_undo);
        assert!(p.can_redo);
        assert_eq!(p.undo_count, 4);
        assert_eq!(p.redo_count, 1);
        assert_eq!(p.tracks.len(), 1);
        assert_eq!(p.tracks[0].instrument, MidiInstrumentKind::MoonlightPiano);
        assert_eq!(p.tracks[0].notes[0].pitch, 62);
        assert_eq!(p.tracks[0].notes[0].velocity, 104);

        let payload = project_to_update_payload(p);
        assert_eq!(payload["name"], "月影夜曲");
        assert_eq!(payload["timeSigNum"], 3);
        assert_eq!(payload["scaleKind"], "minor");
        assert_eq!(payload["loopEnabled"], true);
        assert_eq!(payload["tracks"][0]["instrument"], "moonlight_piano");
        assert_eq!(payload["tracks"][0]["colorHex"], "#8EA6FF");
        assert_eq!(payload["tracks"][0]["channel"], 0);
        assert_eq!(payload["tracks"][0]["notes"][0]["startTick"], 480);
        assert_eq!(payload["tracks"][0]["notes"][0]["durationTick"], 240);
    }

    #[test]
    fn parses_templates_json_and_provides_four_fallback_templates() {
        let raw = json!({
            "data": {
                "templates": [
                    {
                        "id": "tpl-moon",
                        "name": "月光圆舞",
                        "description": "三拍子浪漫序曲",
                        "bpm": 104.0,
                        "timeSigNum": 3,
                        "timeSigDen": 4,
                        "scaleRoot": "D",
                        "scaleKind": "lydian",
                        "trackCount": 4
                    }
                ]
            }
        });
        let templates = parse_midi_templates_json(&raw);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].id, "tpl-moon");
        assert_eq!(templates[0].scale_root, 2);
        assert_eq!(templates[0].scale_kind, MidiScaleKind::Lydian);
        assert_eq!(templates[0].track_count, 4);

        let fallbacks = fallback_midi_templates();
        assert_eq!(fallbacks.len(), 4);
        assert!(fallbacks.iter().all(|t| !t.id.is_empty() && !t.name.is_empty()));
    }

    #[test]
    fn scale_membership_and_snap_work_for_all_six_scales() {
        // C 大调：C D E F G A B，不含 C# / F#
        for p in [60u8, 62, 64, 65, 67, 69, 71] {
            assert!(is_in_scale(p, 0, MidiScaleKind::Major));
        }
        assert!(!is_in_scale(61, 0, MidiScaleKind::Major));
        assert!(!is_in_scale(66, 0, MidiScaleKind::Major));

        // A 自然小调（root = 9）：所有白键皆在调内
        for p in [57u8, 59, 60, 62, 64, 65, 67] {
            assert!(is_in_scale(p, 9, MidiScaleKind::Minor));
        }
        assert!(!is_in_scale(58, 9, MidiScaleKind::Minor));

        // F 梦幻 Lydian（root = 5）：包含增四度 B（pitch 71），不含 Bb（pitch 70）
        assert!(is_in_scale(71, 5, MidiScaleKind::Lydian));
        assert!(!is_in_scale(70, 5, MidiScaleKind::Lydian));

        // C 五声大调（C D E G A）：不含 F(65) 与 B(71)
        assert!(is_in_scale(64, 0, MidiScaleKind::PentatonicMajor));
        assert!(is_in_scale(67, 0, MidiScaleKind::PentatonicMajor));
        assert!(!is_in_scale(65, 0, MidiScaleKind::PentatonicMajor));
        assert!(!is_in_scale(71, 0, MidiScaleKind::PentatonicMajor));

        // A 五声小调（A C D E G）：不含 B(59) 与 F(65)
        assert!(is_in_scale(57, 9, MidiScaleKind::PentatonicMinor));
        assert!(is_in_scale(60, 9, MidiScaleKind::PentatonicMinor));
        assert!(!is_in_scale(59, 9, MidiScaleKind::PentatonicMinor));

        // 半音自由：所有音皆在调内
        assert!(is_in_scale(61, 0, MidiScaleKind::Chromatic));

        // 调内吸附：C#4 (61) 在 C 大调应落回 C4 (60)
        assert_eq!(snap_pitch_to_scale(61, 0, MidiScaleKind::Major), 60);
    }

    #[test]
    fn tick_and_ms_conversions_and_bar_ticks_are_exact() {
        // 120 BPM 下 1 拍（480 ticks）= 500 ms
        assert_eq!(tick_to_ms(480, 120.0, 480), 500);
        assert_eq!(ms_to_tick(500, 120.0, 480), 480);

        // 60 BPM 下 4 拍（1920 ticks）= 4000 ms
        assert_eq!(tick_to_ms(1920, 60.0, 480), 4000);
        assert_eq!(ms_to_tick(4000, 60.0, 480), 1920);

        // 常见拍号小节长度
        assert_eq!(ticks_per_bar(4, 4, 480), 1920);
        assert_eq!(ticks_per_bar(3, 4, 480), 1440);
        assert_eq!(ticks_per_bar(6, 8, 480), 1440);
    }

    #[test]
    fn quantize_grids_and_pitch_transpose_clamping_are_safe() {
        assert_eq!(QuantizeGrid::Quarter.ticks(480), 480);
        assert_eq!(QuantizeGrid::Eighth.ticks(480), 240);
        assert_eq!(QuantizeGrid::Sixteenth.ticks(480), 120);
        assert_eq!(QuantizeGrid::EighthTriplet.ticks(480), 160);

        // 四舍五入吸附与向下格头对齐
        assert_eq!(quantize_tick(350, 240), 240);
        assert_eq!(quantize_tick(370, 240), 480);
        assert_eq!(quantize_floor_tick(370, 240), 240);
        assert_eq!(quantize_tick(315, 160), 320);

        // 移调上下界安全钳位
        assert_eq!(transpose_pitch_clamped(60, 12), 72);
        assert_eq!(transpose_pitch_clamped(122, 12), 127);
        assert_eq!(transpose_pitch_clamped(4, -12), 0);
        assert_eq!(transpose_pitch_clamped(0, -1), 0);
    }

    #[test]
    fn instruments_drum_labels_and_pitch_names_match_contract() {
        assert_eq!(MidiInstrumentKind::ALL.len(), 8);
        for inst in MidiInstrumentKind::ALL {
            assert_eq!(MidiInstrumentKind::from_slug(inst.slug()), inst);
            assert!(!inst.label().is_empty());
        }
        assert!(MidiInstrumentKind::DrumKit.is_drum());
        assert!(!MidiInstrumentKind::MoonlightPiano.is_drum());

        assert_eq!(midi_pitch_name(60), "C4");
        assert_eq!(midi_pitch_name(69), "A4");
        assert_eq!(drum_kit_label(36), Some("底鼓 Kick"));
        assert_eq!(drum_kit_label(38), Some("军鼓 Snare"));
        assert_eq!(drum_kit_label(42), Some("闭镲 HH"));
        assert_eq!(drum_kit_label(46), Some("开镲 OH"));
        assert_eq!(drum_kit_label(39), Some("拍手 Clap"));
        assert_eq!(drum_kit_label(49), Some("吊镲 Crash"));
    }

    #[test]
    fn bar_beat_and_timecode_formatting_reflect_position() {
        assert_eq!(format_bar_beat(0, 4, 4, 480), "01.1.1");
        assert_eq!(format_bar_beat(1920, 4, 4, 480), "02.1.1");
        assert_eq!(format_bar_beat(1920 + 480 + 240, 4, 4, 480), "02.2.3");
        assert_eq!(format_timecode(0), "00:00.00");
        assert_eq!(format_timecode(65_430), "01:05.43");
    }
}
