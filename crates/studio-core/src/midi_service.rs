use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use thiserror::Error;
use uuid::Uuid;

pub const DEFAULT_PPQ: u16 = 480;
pub const MAX_MIDI_UNDO_STEPS: usize = 40;
pub const SYNTH_SAMPLE_RATE: u32 = 48_000;
pub const SYNTH_CHANNELS: u16 = 2;
pub const MAX_SMF_IMPORT_BYTES: usize = 4 * 1024 * 1024;

const MIN_BPM: f32 = 30.0;
const MAX_BPM: f32 = 300.0;
const MAX_PROJECT_NAME_CHARS: usize = 120;
const MAX_TRACK_NAME_CHARS: usize = 80;
const MAX_TRACKS: usize = 64;
const MAX_NOTES_PER_TRACK: usize = 16_384;
const MAX_TOTAL_NOTES: usize = 65_536;
const MAX_RENDER_DURATION_MS: u64 = 10 * 60 * 1000;
const RELEASE_TAIL_MS: u64 = 800;
const DEFAULT_MIN_BARS: u64 = 4;
const DRUM_CHANNEL: u8 = 9;

const ALLOWED_SCALE_KINDS: [&str; 6] = [
    "chromatic",
    "major",
    "minor",
    "lydian",
    "pentatonic_major",
    "pentatonic_minor",
];

const TRACK_COLOR_PALETTE: [&str; 8] = [
    "#818cf8", "#f472b6", "#38bdf8", "#34d399", "#fbbf24", "#c084fc", "#fb7185", "#22d3ee",
];

#[derive(Debug, Error)]
pub enum MidiServiceError {
    #[error("MIDI 资源不存在: {0}")]
    NotFound(String),
    #[error("MIDI 请求无效: {0}")]
    InvalidRequest(String),
    #[error("MIDI I/O 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("MIDI 数据库错误: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("MIDI JSON 序列化错误: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynthInstrument {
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

impl SynthInstrument {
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

    pub fn as_str(self) -> &'static str {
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

    pub fn display_name(self) -> &'static str {
        match self {
            Self::MoonlightPiano => "月光钢琴",
            Self::CelestaBox => "星尘八音盒",
            Self::WarmPad => "温暖铺底",
            Self::ElectricPiano => "罗德斯电钢",
            Self::PluckHarp => "琉璃竖琴",
            Self::SynthBass => "深潜合成贝斯",
            Self::StringEnsemble => "丝绒弦乐群",
            Self::DrumKit => "律动鼓组",
        }
    }

    pub fn gm_program(self) -> u8 {
        match self {
            Self::MoonlightPiano => 0,
            Self::CelestaBox => 8,
            Self::WarmPad => 89,
            Self::ElectricPiano => 4,
            Self::PluckHarp => 46,
            Self::SynthBass => 38,
            Self::StringEnsemble => 48,
            Self::DrumKit => 0,
        }
    }

    pub fn from_gm_program(program: u8, channel: u8) -> Self {
        if channel == DRUM_CHANNEL {
            return Self::DrumKit;
        }
        match program {
            0..=3 => Self::MoonlightPiano,
            4..=7 => Self::ElectricPiano,
            8..=15 => Self::CelestaBox,
            16..=23 | 88..=103 => Self::WarmPad,
            24..=31 | 46 | 104..=111 => Self::PluckHarp,
            32..=39 => Self::SynthBass,
            40..=45 | 47..=55 => Self::StringEnsemble,
            80..=87 => Self::ElectricPiano,
            _ => Self::MoonlightPiano,
        }
    }

    fn reverb_send(self) -> f32 {
        match self {
            Self::MoonlightPiano => 0.24,
            Self::CelestaBox => 0.36,
            Self::WarmPad => 0.38,
            Self::ElectricPiano => 0.20,
            Self::PluckHarp => 0.30,
            Self::SynthBass => 0.06,
            Self::StringEnsemble => 0.34,
            Self::DrumKit => 0.12,
        }
    }
}

fn default_note_pitch() -> u8 {
    60
}

fn default_note_duration_tick() -> u64 {
    DEFAULT_PPQ as u64
}

fn default_note_velocity() -> u8 {
    96
}

fn default_track_vol() -> f32 {
    0.85
}

fn default_track_color() -> String {
    "#818cf8".to_owned()
}

fn default_bpm() -> f32 {
    112.0
}

fn default_time_sig_num() -> u8 {
    4
}

fn default_time_sig_den() -> u8 {
    4
}

fn default_ppq() -> u16 {
    DEFAULT_PPQ
}

fn default_scale_kind() -> String {
    "major".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiNote {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_note_pitch")]
    pub pitch: u8,
    #[serde(default)]
    pub start_tick: u64,
    #[serde(default = "default_note_duration_tick")]
    pub duration_tick: u64,
    #[serde(default = "default_note_velocity")]
    pub velocity: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiTrack {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub instrument: SynthInstrument,
    #[serde(default)]
    pub channel: u8,
    #[serde(default = "default_track_vol")]
    pub volume: f32,
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default = "default_track_color")]
    pub color_hex: String,
    #[serde(default)]
    pub notes: Vec<MidiNote>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiProject {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_bpm")]
    pub bpm: f32,
    #[serde(default = "default_time_sig_num")]
    pub time_sig_num: u8,
    #[serde(default = "default_time_sig_den")]
    pub time_sig_den: u8,
    #[serde(default = "default_ppq")]
    pub ppq: u16,
    #[serde(default)]
    pub scale_root: u8,
    #[serde(default = "default_scale_kind")]
    pub scale_kind: String,
    #[serde(default)]
    pub loop_enabled: bool,
    #[serde(default)]
    pub loop_start_tick: u64,
    #[serde(default)]
    pub loop_end_tick: u64,
    #[serde(default)]
    pub tracks: Vec<MidiTrack>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub beat_markers_ms: Vec<u64>,
    #[serde(default)]
    pub can_undo: bool,
    #[serde(default)]
    pub can_redo: bool,
    #[serde(default)]
    pub undo_count: usize,
    #[serde(default)]
    pub redo_count: usize,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiTemplateInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_bpm")]
    pub bpm: f32,
    #[serde(default)]
    pub scale_label: String,
    #[serde(default)]
    pub track_count: usize,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiProjectCreateRequest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bpm: Option<f32>,
    #[serde(default)]
    pub template_id: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiProjectUpdateRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub bpm: Option<f32>,
    #[serde(default)]
    pub time_sig_num: Option<u8>,
    #[serde(default)]
    pub time_sig_den: Option<u8>,
    #[serde(default)]
    pub scale_root: Option<u8>,
    #[serde(default)]
    pub scale_kind: Option<String>,
    #[serde(default)]
    pub loop_enabled: Option<bool>,
    #[serde(default)]
    pub loop_start_tick: Option<u64>,
    #[serde(default)]
    pub loop_end_tick: Option<u64>,
    #[serde(default)]
    pub tracks: Option<Vec<MidiTrack>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum MidiEdit {
    SetMeta {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        bpm: Option<f32>,
        #[serde(default)]
        time_sig_num: Option<u8>,
        #[serde(default)]
        time_sig_den: Option<u8>,
        #[serde(default)]
        scale_root: Option<u8>,
        #[serde(default)]
        scale_kind: Option<String>,
        #[serde(default)]
        loop_enabled: Option<bool>,
        #[serde(default)]
        loop_start_tick: Option<u64>,
        #[serde(default)]
        loop_end_tick: Option<u64>,
    },
    AddTrack {
        track: MidiTrack,
    },
    UpdateTrack {
        track_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        instrument: Option<SynthInstrument>,
        #[serde(default)]
        volume: Option<f32>,
        #[serde(default)]
        pan: Option<f32>,
        #[serde(default)]
        muted: Option<bool>,
        #[serde(default)]
        solo: Option<bool>,
        #[serde(default)]
        color_hex: Option<String>,
    },
    RemoveTrack {
        track_id: String,
    },
    AddNotes {
        track_id: String,
        #[serde(default)]
        notes: Vec<MidiNote>,
    },
    UpdateNote {
        track_id: String,
        note: MidiNote,
    },
    RemoveNotes {
        track_id: String,
        #[serde(default)]
        note_ids: Vec<String>,
    },
    ClearTrack {
        track_id: String,
    },
    ReplaceTracks {
        #[serde(default)]
        tracks: Vec<MidiTrack>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedMidiAudio {
    pub wav_bytes: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub beat_markers_ms: Vec<u64>,
}

// ============================================================================
// 持久化文档与 Undo / Redo 历史
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MidiProjectDoc {
    #[serde(default = "default_doc_version")]
    version: u32,
    #[serde(default = "default_bpm")]
    bpm: f32,
    #[serde(default = "default_time_sig_num")]
    time_sig_num: u8,
    #[serde(default = "default_time_sig_den")]
    time_sig_den: u8,
    #[serde(default = "default_ppq")]
    ppq: u16,
    #[serde(default)]
    scale_root: u8,
    #[serde(default = "default_scale_kind")]
    scale_kind: String,
    #[serde(default)]
    loop_enabled: bool,
    #[serde(default)]
    loop_start_tick: u64,
    #[serde(default)]
    loop_end_tick: u64,
    #[serde(default)]
    tracks: Vec<MidiTrack>,
    #[serde(default)]
    created_at: String,
}

fn default_doc_version() -> u32 {
    1
}

impl MidiProjectDoc {
    fn from_project(project: &MidiProject) -> Self {
        Self {
            version: 1,
            bpm: project.bpm,
            time_sig_num: project.time_sig_num,
            time_sig_den: project.time_sig_den,
            ppq: project.ppq,
            scale_root: project.scale_root,
            scale_kind: project.scale_kind.clone(),
            loop_enabled: project.loop_enabled,
            loop_start_tick: project.loop_start_tick,
            loop_end_tick: project.loop_end_tick,
            tracks: project.tracks.clone(),
            created_at: project.created_at.clone(),
        }
    }

    fn into_project(self, id: String, name: String, updated_at: String) -> MidiProject {
        let created_at = if self.created_at.trim().is_empty() {
            updated_at.clone()
        } else {
            self.created_at
        };
        let mut project = MidiProject {
            id,
            name,
            bpm: self.bpm,
            time_sig_num: self.time_sig_num,
            time_sig_den: self.time_sig_den,
            ppq: if self.ppq == 0 { DEFAULT_PPQ } else { self.ppq },
            scale_root: self.scale_root % 12,
            scale_kind: if ALLOWED_SCALE_KINDS.contains(&self.scale_kind.as_str()) {
                self.scale_kind
            } else {
                default_scale_kind()
            },
            loop_enabled: self.loop_enabled,
            loop_start_tick: self.loop_start_tick,
            loop_end_tick: self.loop_end_tick,
            tracks: self.tracks,
            duration_ms: 0,
            beat_markers_ms: Vec::new(),
            can_undo: false,
            can_redo: false,
            undo_count: 0,
            redo_count: 0,
            created_at,
            updated_at,
        };
        recompute_project_timing(&mut project);
        project
    }
}

#[derive(Clone, Debug)]
struct MidiSnapshot {
    name: String,
    bpm: f32,
    time_sig_num: u8,
    time_sig_den: u8,
    ppq: u16,
    scale_root: u8,
    scale_kind: String,
    loop_enabled: bool,
    loop_start_tick: u64,
    loop_end_tick: u64,
    tracks: Vec<MidiTrack>,
    updated_at: String,
}

impl MidiSnapshot {
    fn from_project(project: &MidiProject) -> Self {
        Self {
            name: project.name.clone(),
            bpm: project.bpm,
            time_sig_num: project.time_sig_num,
            time_sig_den: project.time_sig_den,
            ppq: project.ppq,
            scale_root: project.scale_root,
            scale_kind: project.scale_kind.clone(),
            loop_enabled: project.loop_enabled,
            loop_start_tick: project.loop_start_tick,
            loop_end_tick: project.loop_end_tick,
            tracks: project.tracks.clone(),
            updated_at: project.updated_at.clone(),
        }
    }

    fn apply_to(&self, project: &mut MidiProject) {
        project.name = self.name.clone();
        project.bpm = self.bpm;
        project.time_sig_num = self.time_sig_num;
        project.time_sig_den = self.time_sig_den;
        project.ppq = self.ppq;
        project.scale_root = self.scale_root;
        project.scale_kind = self.scale_kind.clone();
        project.loop_enabled = self.loop_enabled;
        project.loop_start_tick = self.loop_start_tick;
        project.loop_end_tick = self.loop_end_tick;
        project.tracks = self.tracks.clone();
        project.updated_at = self.updated_at.clone();
        recompute_project_timing(project);
    }
}

#[derive(Clone, Debug, Default)]
struct MidiProjectHistory {
    undo_stack: VecDeque<MidiSnapshot>,
    redo_stack: VecDeque<MidiSnapshot>,
}

impl MidiProjectHistory {
    fn push_undo(&mut self, snapshot: MidiSnapshot) {
        if self.undo_stack.len() >= MAX_MIDI_UNDO_STEPS {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
        self.redo_stack.clear();
    }

    fn peek_undo(&self) -> Option<&MidiSnapshot> {
        self.undo_stack.back()
    }

    fn commit_undo(&mut self, current: MidiSnapshot) {
        if self.undo_stack.pop_back().is_some() {
            if self.redo_stack.len() >= MAX_MIDI_UNDO_STEPS {
                self.redo_stack.pop_front();
            }
            self.redo_stack.push_back(current);
        }
    }

    fn peek_redo(&self) -> Option<&MidiSnapshot> {
        self.redo_stack.back()
    }

    fn commit_redo(&mut self, current: MidiSnapshot) {
        if self.redo_stack.pop_back().is_some() {
            if self.undo_stack.len() >= MAX_MIDI_UNDO_STEPS {
                self.undo_stack.pop_front();
            }
            self.undo_stack.push_back(current);
        }
    }

    fn counts(&self) -> (usize, usize) {
        (self.undo_stack.len(), self.redo_stack.len())
    }
}

fn apply_history_counts(project: &mut MidiProject, undo_count: usize, redo_count: usize) {
    project.can_undo = undo_count > 0;
    project.can_redo = redo_count > 0;
    project.undo_count = undo_count;
    project.redo_count = redo_count;
}

// ============================================================================
// 时间换算与字段校验
// ============================================================================

pub fn tick_to_ms(tick: u64, bpm: f32, ppq: u16) -> f64 {
    let safe_bpm = if bpm.is_finite() && bpm >= MIN_BPM {
        bpm.clamp(MIN_BPM, MAX_BPM) as f64
    } else {
        default_bpm() as f64
    };
    let safe_ppq = ppq.max(1) as f64;
    (tick as f64) * 60_000.0 / (safe_bpm * safe_ppq)
}

fn ticks_per_beat(ppq: u16, time_sig_den: u8) -> u64 {
    let den = match time_sig_den {
        1 | 2 | 4 | 8 | 16 | 32 => time_sig_den as u64,
        _ => 4,
    };
    ((ppq.max(1) as u64) * 4 / den).max(1)
}

fn ticks_per_bar(ppq: u16, time_sig_num: u8, time_sig_den: u8) -> u64 {
    let num = time_sig_num.clamp(1, 32) as u64;
    ticks_per_beat(ppq, time_sig_den).saturating_mul(num)
}

pub fn recompute_project_timing(project: &mut MidiProject) {
    let ppq = project.ppq.max(1);
    let bpm = if project.bpm.is_finite() {
        project.bpm.clamp(MIN_BPM, MAX_BPM)
    } else {
        default_bpm()
    };
    let bar_ticks = ticks_per_bar(ppq, project.time_sig_num, project.time_sig_den);
    let min_ticks = bar_ticks.saturating_mul(DEFAULT_MIN_BARS);
    let min_duration_ms = tick_to_ms(min_ticks, bpm, ppq).round() as u64;

    let max_note_end_tick = project
        .tracks
        .iter()
        .flat_map(|t| t.notes.iter())
        .map(|n| n.start_tick.saturating_add(n.duration_tick))
        .max()
        .unwrap_or(0);

    let duration_ms = if max_note_end_tick > 0 {
        let end_with_tail =
            (tick_to_ms(max_note_end_tick, bpm, ppq).ceil() as u64).saturating_add(RELEASE_TAIL_MS);
        end_with_tail.max(min_duration_ms)
    } else {
        min_duration_ms
    };
    project.duration_ms = duration_ms.min(MAX_RENDER_DURATION_MS);

    let beat_ms = 60_000.0 / (bpm as f64);
    let mut markers = Vec::new();
    let mut idx: u64 = 0;
    loop {
        let t_ms = (idx as f64 * beat_ms).round() as u64;
        if t_ms >= project.duration_ms {
            break;
        }
        markers.push(t_ms);
        idx += 1;
        if idx > 16_384 {
            break;
        }
    }
    project.beat_markers_ms = markers;
}

fn validate_project_name(raw: &str) -> Result<String, MidiServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MidiServiceError::InvalidRequest("工程名称不能为空".into()));
    }
    if trimmed.chars().count() > MAX_PROJECT_NAME_CHARS {
        return Err(MidiServiceError::InvalidRequest(format!(
            "工程名称长度不能超过 {MAX_PROJECT_NAME_CHARS} 个字符"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_bpm(bpm: f32) -> Result<f32, MidiServiceError> {
    if !bpm.is_finite() || !(MIN_BPM..=MAX_BPM).contains(&bpm) {
        return Err(MidiServiceError::InvalidRequest(format!(
            "BPM 必须在 {MIN_BPM} 到 {MAX_BPM} 之间"
        )));
    }
    Ok(bpm)
}

fn validate_time_sig(num: u8, den: u8) -> Result<(u8, u8), MidiServiceError> {
    if !(1..=32).contains(&num) {
        return Err(MidiServiceError::InvalidRequest(
            "拍号分子必须在 1 到 32 之间".into(),
        ));
    }
    if !matches!(den, 1 | 2 | 4 | 8 | 16 | 32) {
        return Err(MidiServiceError::InvalidRequest(
            "拍号分母必须为 1/2/4/8/16/32".into(),
        ));
    }
    Ok((num, den))
}

fn validate_scale_root(root: u8) -> Result<u8, MidiServiceError> {
    if root > 11 {
        return Err(MidiServiceError::InvalidRequest(
            "调式主音 scaleRoot 必须在 0 到 11 之间".into(),
        ));
    }
    Ok(root)
}

fn validate_scale_kind(kind: &str) -> Result<String, MidiServiceError> {
    let normalized = kind.trim().to_ascii_lowercase();
    if !ALLOWED_SCALE_KINDS.contains(&normalized.as_str()) {
        return Err(MidiServiceError::InvalidRequest(format!(
            "不支持的音阶类型 scaleKind: {kind}"
        )));
    }
    Ok(normalized)
}

fn validate_and_normalize_note(note: &mut MidiNote) -> Result<(), MidiServiceError> {
    if note.pitch > 127 {
        return Err(MidiServiceError::InvalidRequest(format!(
            "音高 pitch 必须在 0..=127 之间，实际为 {}",
            note.pitch
        )));
    }
    if note.duration_tick < 1 {
        return Err(MidiServiceError::InvalidRequest(
            "音符时值 durationTick 必须 >= 1".into(),
        ));
    }
    if !(1..=127).contains(&note.velocity) {
        return Err(MidiServiceError::InvalidRequest(format!(
            "音符力度 velocity 必须在 1..=127 之间，实际为 {}",
            note.velocity
        )));
    }
    if note.id.trim().is_empty() {
        note.id = Uuid::new_v4().to_string();
    } else {
        note.id = note.id.trim().to_owned();
    }
    Ok(())
}

fn validate_track_volume(volume: f32) -> Result<f32, MidiServiceError> {
    if !volume.is_finite() || !(0.0..=2.0).contains(&volume) {
        return Err(MidiServiceError::InvalidRequest(
            "轨道音量 volume 必须在 0.0..=2.0 之间".into(),
        ));
    }
    Ok(volume)
}

fn validate_track_pan(pan: f32) -> Result<f32, MidiServiceError> {
    if !pan.is_finite() || !(-1.0..=1.0).contains(&pan) {
        return Err(MidiServiceError::InvalidRequest(
            "轨道声像 pan 必须在 -1.0..=1.0 之间".into(),
        ));
    }
    Ok(pan)
}

fn validate_and_normalize_track(
    track: &mut MidiTrack,
    fallback_index: usize,
) -> Result<(), MidiServiceError> {
    if track.id.trim().is_empty() {
        track.id = Uuid::new_v4().to_string();
    } else {
        track.id = track.id.trim().to_owned();
    }
    let trimmed_name = track.name.trim();
    if trimmed_name.is_empty() {
        track.name = track.instrument.display_name().to_owned();
    } else if trimmed_name.chars().count() > MAX_TRACK_NAME_CHARS {
        return Err(MidiServiceError::InvalidRequest(format!(
            "轨道名称长度不能超过 {MAX_TRACK_NAME_CHARS} 个字符"
        )));
    } else {
        track.name = trimmed_name.to_owned();
    }
    track.volume = validate_track_volume(track.volume)?;
    track.pan = validate_track_pan(track.pan)?;
    if track.color_hex.trim().is_empty() {
        track.color_hex = TRACK_COLOR_PALETTE[fallback_index % TRACK_COLOR_PALETTE.len()].to_owned();
    } else {
        track.color_hex = track.color_hex.trim().to_owned();
    }
    if track.instrument == SynthInstrument::DrumKit {
        track.channel = DRUM_CHANNEL;
    } else if track.channel > 15 {
        return Err(MidiServiceError::InvalidRequest(
            "MIDI 通道 channel 必须在 0..=15 之间".into(),
        ));
    }
    if track.notes.len() > MAX_NOTES_PER_TRACK {
        return Err(MidiServiceError::InvalidRequest(format!(
            "单轨音符数量不能超过 {MAX_NOTES_PER_TRACK}"
        )));
    }
    let mut seen_note_ids = HashSet::with_capacity(track.notes.len());
    for note in &mut track.notes {
        validate_and_normalize_note(note)?;
        if !seen_note_ids.insert(note.id.clone()) {
            note.id = Uuid::new_v4().to_string();
            seen_note_ids.insert(note.id.clone());
        }
    }
    track
        .notes
        .sort_by_key(|note| (note.start_tick, note.pitch, note.duration_tick));
    Ok(())
}

fn validate_and_normalize_tracks(tracks: &mut Vec<MidiTrack>) -> Result<(), MidiServiceError> {
    if tracks.len() > MAX_TRACKS {
        return Err(MidiServiceError::InvalidRequest(format!(
            "轨道总数不能超过 {MAX_TRACKS}"
        )));
    }
    let mut total_notes = 0usize;
    let mut seen_track_ids = HashSet::with_capacity(tracks.len());
    for (idx, track) in tracks.iter_mut().enumerate() {
        validate_and_normalize_track(track, idx)?;
        if !seen_track_ids.insert(track.id.clone()) {
            return Err(MidiServiceError::InvalidRequest(format!(
                "存在重复轨道 ID: {}",
                track.id
            )));
        }
        total_notes = total_notes.saturating_add(track.notes.len());
    }
    if total_notes > MAX_TOTAL_NOTES {
        return Err(MidiServiceError::InvalidRequest(format!(
            "工程总音符数量不能超过 {MAX_TOTAL_NOTES}"
        )));
    }
    Ok(())
}

fn validate_loop_range(start: u64, end: u64) -> Result<(), MidiServiceError> {
    if end > 0 && end <= start {
        return Err(MidiServiceError::InvalidRequest(
            "循环结束位置 loopEndTick 必须大于 loopStartTick".into(),
        ));
    }
    Ok(())
}

// ============================================================================
// 4 套内置高品质原创编曲模板
// ============================================================================

struct BuiltinTemplateSpec {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    scale_label: &'static str,
    builder: fn() -> MidiProject,
}

const BUILTIN_TEMPLATES: [BuiltinTemplateSpec; 4] = [
    BuiltinTemplateSpec {
        id: "moonlight_nocturne",
        name: "月影夜曲 · D 小调",
        description: "温柔抒情的 104 BPM 夜间编曲，含月光钢琴、星尘八音盒、温暖铺底与深影贝斯。",
        scale_label: "D 小调",
        builder: build_template_moonlight_nocturne,
    },
    BuiltinTemplateSpec {
        id: "starlight_waltz",
        name: "星环漫步 · C Lydian",
        description: "3/4 拍梦幻星际圆舞曲，含琉璃竖琴琶音、罗德斯电钢主旋律、丝绒弦乐与轻盈鼓点。",
        scale_label: "C Lydian",
        builder: build_template_starlight_waltz,
    },
    BuiltinTemplateSpec {
        id: "cyber_pulse",
        name: "赛博脉冲 · F 小调",
        description: "128 BPM 霓虹电子脉冲律动，含切分电钢和弦、八度滚动贝斯与完整电子鼓组。",
        scale_label: "F 小调",
        builder: build_template_cyber_pulse,
    },
    BuiltinTemplateSpec {
        id: "dawn_overture",
        name: "晨曦序曲 · G 大调",
        description: "96 BPM 明亮温暖的晨光序曲，含钢琴主奏、渐进丝绒弦乐群与清露竖琴织体。",
        scale_label: "G 大调",
        builder: build_template_dawn_overture,
    },
];

fn mk_note(pitch: u8, start_tick: u64, duration_tick: u64, velocity: u8) -> MidiNote {
    MidiNote {
        id: Uuid::new_v4().to_string(),
        pitch,
        start_tick,
        duration_tick: duration_tick.max(1),
        velocity: velocity.clamp(1, 127),
    }
}

fn push_chord(
    notes: &mut Vec<MidiNote>,
    pitches: &[u8],
    start_tick: u64,
    duration_tick: u64,
    velocity: u8,
) {
    for &p in pitches {
        notes.push(mk_note(p, start_tick, duration_tick, velocity));
    }
}

fn build_template_moonlight_nocturne() -> MidiProject {
    let q = DEFAULT_PPQ as u64; // 480
    let e = q / 2; // 240
    let bar = q * 4; // 1920

    // 8 小节和声：Dm9 | Bbmaj7 | Gm7 | A7sus4->A7 | Dm9 | C6/9 | Bbmaj7 | A7->Dm
    let mut piano_notes = Vec::new();
    let lh_arps: [[u8; 4]; 8] = [
        [50, 57, 62, 65], // Dm
        [46, 53, 58, 62], // Bbmaj7
        [43, 50, 55, 58], // Gm7
        [45, 52, 57, 61], // A7
        [50, 57, 62, 65], // Dm
        [48, 55, 60, 64], // C
        [46, 53, 58, 62], // Bbmaj7
        [45, 52, 57, 61], // A7
    ];
    for (b, arp) in lh_arps.iter().enumerate() {
        let base = b as u64 * bar;
        let pattern = [0usize, 1, 2, 3, 2, 1, 2, 3];
        for (step, &idx) in pattern.iter().enumerate() {
            let vel = if step == 0 { 76 } else if step == 4 { 68 } else { 58 };
            piano_notes.push(mk_note(arp[idx], base + step as u64 * e, e + 120, vel));
        }
    }
    // 右手夜曲主旋律
    let melody: [(u64, u64, u8, u8); 28] = [
        // Bar 1 (Dm9)
        (0, q + e, 69, 92),
        (q + e, e, 72, 86),
        (2 * q, q, 76, 95),
        (3 * q, q, 74, 88),
        // Bar 2 (Bbmaj7)
        (bar, q + e, 74, 90),
        (bar + q + e, e, 72, 84),
        (bar + 2 * q, 2 * q - 40, 69, 88),
        // Bar 3 (Gm7)
        (2 * bar, q, 67, 86),
        (2 * bar + q, e, 69, 84),
        (2 * bar + q + e, e, 70, 88),
        (2 * bar + 2 * q, q, 74, 92),
        (2 * bar + 3 * q, q, 72, 86),
        // Bar 4 (A7sus4 -> A7)
        (3 * bar, 2 * q, 69, 86),
        (3 * bar + 2 * q, 2 * q - 60, 67, 82),
        // Bar 5 (Dm9)
        (4 * bar, q + e, 74, 94),
        (4 * bar + q + e, e, 76, 92),
        (4 * bar + 2 * q, q, 77, 98),
        (4 * bar + 3 * q, q, 76, 90),
        // Bar 6 (C6/9)
        (5 * bar, q + e, 72, 90),
        (5 * bar + q + e, e, 74, 88),
        (5 * bar + 2 * q, 2 * q - 40, 76, 92),
        // Bar 7 (Bbmaj7)
        (6 * bar, q, 74, 92),
        (6 * bar + q, q, 72, 86),
        (6 * bar + 2 * q, q, 69, 88),
        (6 * bar + 3 * q, q, 67, 84),
        // Bar 8 (A7 -> Dm 尾句)
        (7 * bar, q + e, 69, 90),
        (7 * bar + q + e, e, 67, 82),
        (7 * bar + 2 * q, 2 * q, 62, 88),
    ];
    for (start, dur, pitch, vel) in melody {
        piano_notes.push(mk_note(pitch, start, dur, vel));
    }

    // 八音盒晶莹高音点缀
    let mut celesta_notes = Vec::new();
    let sparkle: [(u64, u8); 16] = [
        (2 * q, 81),
        (3 * q + e, 84),
        (bar + 2 * q, 81),
        (bar + 3 * q, 86),
        (2 * bar + 2 * q, 82),
        (2 * bar + 3 * q + e, 81),
        (3 * bar + 2 * q, 79),
        (3 * bar + 3 * q, 81),
        (4 * bar + 2 * q, 86),
        (4 * bar + 3 * q + e, 88),
        (5 * bar + 2 * q, 84),
        (5 * bar + 3 * q, 88),
        (6 * bar + 2 * q, 81),
        (6 * bar + 3 * q, 86),
        (7 * bar + 2 * q, 81),
        (7 * bar + 3 * q, 74),
    ];
    for (start, pitch) in sparkle {
        celesta_notes.push(mk_note(pitch, start, q + e, 74));
    }

    // 温暖铺底和声垫
    let mut pad_notes = Vec::new();
    let pad_chords: [&[u8]; 8] = [
        &[50, 57, 60, 65],
        &[46, 53, 57, 62],
        &[43, 50, 53, 58],
        &[45, 52, 55, 61],
        &[50, 57, 60, 64],
        &[48, 55, 57, 64],
        &[46, 53, 57, 62],
        &[45, 52, 57, 61],
    ];
    for (b, chord) in pad_chords.iter().enumerate() {
        push_chord(&mut pad_notes, chord, b as u64 * bar, bar - 40, 66);
    }

    // 深影贝斯
    let mut bass_notes = Vec::new();
    let bass_roots: [(u8, u8); 8] = [
        (38, 45), // D2 -> A2
        (34, 41), // Bb1 -> F2
        (31, 38), // G1 -> D2
        (33, 40), // A1 -> E2
        (38, 45), // D2 -> A2
        (36, 43), // C2 -> G2
        (34, 41), // Bb1 -> F2
        (33, 38), // A1 -> D2
    ];
    for (b, (root, fifth)) in bass_roots.iter().enumerate() {
        let base = b as u64 * bar;
        bass_notes.push(mk_note(*root, base, 3 * q - 20, 88));
        bass_notes.push(mk_note(*fifth, base + 3 * q, q - 20, 78));
    }

    let now = Utc::now().to_rfc3339();
    let mut project = MidiProject {
        id: Uuid::new_v4().to_string(),
        name: "月影夜曲 · D 小调".to_owned(),
        bpm: 104.0,
        time_sig_num: 4,
        time_sig_den: 4,
        ppq: DEFAULT_PPQ,
        scale_root: 2,
        scale_kind: "minor".to_owned(),
        loop_enabled: true,
        loop_start_tick: 0,
        loop_end_tick: 8 * bar,
        tracks: vec![
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "月光钢琴".to_owned(),
                instrument: SynthInstrument::MoonlightPiano,
                channel: 0,
                volume: 0.88,
                pan: -0.10,
                muted: false,
                solo: false,
                color_hex: "#818cf8".to_owned(),
                notes: piano_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "星尘八音盒".to_owned(),
                instrument: SynthInstrument::CelestaBox,
                channel: 1,
                volume: 0.58,
                pan: 0.28,
                muted: false,
                solo: false,
                color_hex: "#f472b6".to_owned(),
                notes: celesta_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "月雾暖铺底".to_owned(),
                instrument: SynthInstrument::WarmPad,
                channel: 2,
                volume: 0.52,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#38bdf8".to_owned(),
                notes: pad_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "深影贝斯".to_owned(),
                instrument: SynthInstrument::SynthBass,
                channel: 3,
                volume: 0.72,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#34d399".to_owned(),
                notes: bass_notes,
            },
        ],
        duration_ms: 0,
        beat_markers_ms: Vec::new(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    recompute_project_timing(&mut project);
    project
}

fn build_template_starlight_waltz() -> MidiProject {
    let q = DEFAULT_PPQ as u64; // 480
    let e = q / 2; // 240
    let bar = q * 3; // 3/4 拍 = 1440 ticks

    // 8 小节 C Lydian 圆舞曲：Cmaj7 | D/C | Em7 | Bm7 | Cmaj7 | D6 | Am9 | Gmaj7
    let mut harp_notes = Vec::new();
    let harp_arps: [[u8; 6]; 8] = [
        [48, 55, 59, 64, 66, 67], // Cmaj7#11
        [48, 57, 62, 66, 69, 66], // D/C
        [52, 59, 62, 67, 71, 67], // Em7
        [47, 54, 59, 62, 66, 62], // Bm7
        [48, 55, 60, 64, 67, 71], // Cmaj7
        [50, 57, 62, 66, 69, 66], // D6
        [45, 52, 57, 60, 64, 67], // Am7
        [43, 50, 55, 59, 62, 66], // Gmaj7
    ];
    for (b, arp) in harp_arps.iter().enumerate() {
        let base = b as u64 * bar;
        for (i, &p) in arp.iter().enumerate() {
            let vel = if i == 0 { 86 } else { 68 };
            harp_notes.push(mk_note(p, base + i as u64 * e, e + 160, vel));
        }
    }

    // 电钢梦幻 Lydian 旋律（突出 F#=66/78 色彩）
    let mut ep_notes = Vec::new();
    let ep_melody: [(u64, u64, u8, u8); 20] = [
        (0, 2 * q, 71, 90),
        (2 * q, q, 74, 86),
        (bar, q + e, 78, 94), // F#5 Lydian 闪光
        (bar + q + e, e, 79, 92),
        (bar + 2 * q, q, 76, 86),
        (2 * bar, 2 * q, 79, 92),
        (2 * bar + 2 * q, q, 76, 86),
        (3 * bar, q + e, 74, 88),
        (3 * bar + q + e, e, 71, 82),
        (3 * bar + 2 * q, q, 69, 80),
        (4 * bar, 2 * q, 71, 90),
        (4 * bar + 2 * q, q, 76, 92),
        (5 * bar, q, 78, 96),
        (5 * bar + q, q, 81, 98),
        (5 * bar + 2 * q, q, 79, 90),
        (6 * bar, 2 * q, 76, 88),
        (6 * bar + 2 * q, q, 74, 86),
        (7 * bar, q, 71, 88),
        (7 * bar + q, q, 74, 86),
        (7 * bar + 2 * q, q, 71, 82),
    ];
    for (start, dur, pitch, vel) in ep_melody {
        ep_notes.push(mk_note(pitch, start, dur, vel));
    }

    // 丝绒弦乐群长音托底
    let mut strings_notes = Vec::new();
    let string_chords: [&[u8]; 8] = [
        &[48, 60, 64, 67],
        &[48, 62, 66, 69],
        &[52, 59, 64, 67],
        &[47, 59, 62, 66],
        &[48, 60, 64, 71],
        &[50, 62, 66, 69],
        &[45, 57, 60, 64],
        &[43, 55, 59, 66],
    ];
    for (b, chord) in string_chords.iter().enumerate() {
        push_chord(&mut strings_notes, chord, b as u64 * bar, bar - 30, 68);
    }

    // 3/4 轻盈华尔兹鼓组
    let mut drum_notes = Vec::new();
    for b in 0..8u64 {
        let base = b * bar;
        drum_notes.push(mk_note(36, base, e, 76)); // Beat 1 轻底鼓
        drum_notes.push(mk_note(42, base + q, e / 2, 58)); // Beat 2 闭镲
        drum_notes.push(mk_note(37, base + q, e / 2, 54)); // Beat 2 轻边击
        drum_notes.push(mk_note(42, base + 2 * q, e / 2, 52)); // Beat 3 闭镲
        if b == 0 || b == 4 {
            drum_notes.push(mk_note(49, base, q, 56)); // 段落 Crash
        }
    }

    let now = Utc::now().to_rfc3339();
    let mut project = MidiProject {
        id: Uuid::new_v4().to_string(),
        name: "星环漫步 · C Lydian".to_owned(),
        bpm: 118.0,
        time_sig_num: 3,
        time_sig_den: 4,
        ppq: DEFAULT_PPQ,
        scale_root: 0,
        scale_kind: "lydian".to_owned(),
        loop_enabled: true,
        loop_start_tick: 0,
        loop_end_tick: 8 * bar,
        tracks: vec![
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "琉璃竖琴".to_owned(),
                instrument: SynthInstrument::PluckHarp,
                channel: 0,
                volume: 0.82,
                pan: -0.24,
                muted: false,
                solo: false,
                color_hex: "#c084fc".to_owned(),
                notes: harp_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "星光 Rhodes".to_owned(),
                instrument: SynthInstrument::ElectricPiano,
                channel: 1,
                volume: 0.78,
                pan: 0.18,
                muted: false,
                solo: false,
                color_hex: "#fbbf24".to_owned(),
                notes: ep_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "丝绒弦乐群".to_owned(),
                instrument: SynthInstrument::StringEnsemble,
                channel: 2,
                volume: 0.56,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#60a5fa".to_owned(),
                notes: strings_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "星尘轻鼓".to_owned(),
                instrument: SynthInstrument::DrumKit,
                channel: DRUM_CHANNEL,
                volume: 0.58,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#fb7185".to_owned(),
                notes: drum_notes,
            },
        ],
        duration_ms: 0,
        beat_markers_ms: Vec::new(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    recompute_project_timing(&mut project);
    project
}

fn build_template_cyber_pulse() -> MidiProject {
    let q = DEFAULT_PPQ as u64; // 480
    let e = q / 2; // 240
    let s = q / 4; // 120
    let bar = q * 4; // 1920

    // 8 小节 F 小调：Fm7 | Fm7 | DbMaj7 | DbMaj7 | Eb6 | Eb6 | Cm7 | C7
    let mut ep_notes = Vec::new();
    let stabs: [&[u8]; 8] = [
        &[60, 63, 65, 68], // Fm7
        &[60, 63, 65, 68],
        &[60, 61, 65, 68], // DbMaj7
        &[60, 61, 65, 68],
        &[60, 63, 67, 70], // Eb6
        &[60, 63, 67, 70],
        &[58, 60, 63, 67], // Cm7
        &[58, 60, 64, 67], // C7
    ];
    for (b, chord) in stabs.iter().enumerate() {
        let base = b as u64 * bar;
        push_chord(&mut ep_notes, chord, base, e + s, 84);
        push_chord(&mut ep_notes, chord, base + q + e, e, 78);
        push_chord(&mut ep_notes, chord, base + 2 * q + e, e + s, 82);
        push_chord(&mut ep_notes, chord, base + 3 * q + e, e - 20, 74);
    }
    // 高音切分 Synth Lead 乐句
    let lead: [(u64, u64, u8, u8); 18] = [
        (q, e, 77, 94),
        (q + e, e, 75, 88),
        (2 * q, q, 72, 92),
        (bar + q, e, 75, 92),
        (bar + q + e, e, 77, 96),
        (bar + 2 * q, q, 80, 100),
        (2 * bar + e, e, 77, 92),
        (2 * bar + q, q, 75, 90),
        (3 * bar + q, e, 72, 90),
        (3 * bar + 2 * q, q, 73, 94),
        (4 * bar, q, 75, 94),
        (4 * bar + 2 * q, e, 79, 96),
        (4 * bar + 2 * q + e, e, 77, 90),
        (5 * bar + q, q, 75, 92),
        (6 * bar, q, 72, 92),
        (6 * bar + 2 * q, q, 75, 94),
        (7 * bar, q, 76, 96),
        (7 * bar + 2 * q, q + e, 79, 100),
    ];
    for (start, dur, pitch, vel) in lead {
        ep_notes.push(mk_note(pitch, start, dur, vel));
    }

    // 标志性八度驱动脉冲 Bassline
    let mut bass_notes = Vec::new();
    let bass_roots: [u8; 8] = [41, 41, 37, 37, 39, 39, 36, 36]; // F2, Db2, Eb2, C2
    for (b, &root) in bass_roots.iter().enumerate() {
        let base = b as u64 * bar;
        for step in 0..8u64 {
            let pitch = if step % 2 == 1 { root + 12 } else { root };
            let vel = if step % 2 == 0 { 102 } else { 84 };
            bass_notes.push(mk_note(pitch, base + step * e, e - 30, vel));
        }
    }

    // 赛博电子鼓组
    let mut drum_notes = Vec::new();
    for b in 0..8u64 {
        let base = b * bar;
        // Four-on-the-floor Kick
        for beat in 0..4u64 {
            drum_notes.push(mk_note(36, base + beat * q, e, 108));
        }
        // 2 & 4 拍 Snare + Clap 叠加
        for &beat in &[1u64, 3u64] {
            drum_notes.push(mk_note(38, base + beat * q, e, 100));
            drum_notes.push(mk_note(39, base + beat * q, e, 84));
        }
        // 16 分摇摆 Closed / Open Hi-Hat
        for step in 0..8u64 {
            let t = base + step * e;
            if step == 3 || step == 7 {
                drum_notes.push(mk_note(46, t, e - 20, 74)); // Open Hat
            } else {
                drum_notes.push(mk_note(42, t, s, if step % 2 == 0 { 66 } else { 78 }));
            }
        }
        if b == 0 || b == 4 {
            drum_notes.push(mk_note(49, base, q, 82)); // Crash
        }
        // 第 4 / 8 小节尾拍 Tom 过门
        if b == 3 || b == 7 {
            drum_notes.push(mk_note(50, base + 3 * q, s, 90));
            drum_notes.push(mk_note(47, base + 3 * q + s, s, 92));
            drum_notes.push(mk_note(45, base + 3 * q + 2 * s, s, 96));
            drum_notes.push(mk_note(43, base + 3 * q + 3 * s, s, 100));
        }
    }

    let now = Utc::now().to_rfc3339();
    let mut project = MidiProject {
        id: Uuid::new_v4().to_string(),
        name: "赛博脉冲 · F 小调".to_owned(),
        bpm: 128.0,
        time_sig_num: 4,
        time_sig_den: 4,
        ppq: DEFAULT_PPQ,
        scale_root: 5,
        scale_kind: "minor".to_owned(),
        loop_enabled: true,
        loop_start_tick: 0,
        loop_end_tick: 8 * bar,
        tracks: vec![
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "霓虹电钢".to_owned(),
                instrument: SynthInstrument::ElectricPiano,
                channel: 0,
                volume: 0.84,
                pan: 0.14,
                muted: false,
                solo: false,
                color_hex: "#22d3ee".to_owned(),
                notes: ep_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "脉冲低音".to_owned(),
                instrument: SynthInstrument::SynthBass,
                channel: 1,
                volume: 0.88,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#a855f7".to_owned(),
                notes: bass_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "赛博鼓组".to_owned(),
                instrument: SynthInstrument::DrumKit,
                channel: DRUM_CHANNEL,
                volume: 0.86,
                pan: 0.0,
                muted: false,
                solo: false,
                color_hex: "#f43f5e".to_owned(),
                notes: drum_notes,
            },
        ],
        duration_ms: 0,
        beat_markers_ms: Vec::new(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    recompute_project_timing(&mut project);
    project
}

fn build_template_dawn_overture() -> MidiProject {
    let q = DEFAULT_PPQ as u64; // 480
    let e = q / 2; // 240
    let bar = q * 4; // 1920

    // 8 小节 G 大调：Gmaj9 | D/F# | Em7 | Bm7 | Cmaj9 | G/B | Am7 | D7sus4->D7
    let mut piano_notes = Vec::new();
    let piano_chords: [&[u8]; 8] = [
        &[43, 55, 59, 62], // G
        &[42, 54, 57, 62], // D/F#
        &[40, 52, 55, 59], // Em
        &[47, 54, 59, 62], // Bm
        &[48, 55, 60, 64], // C
        &[47, 55, 59, 62], // G/B
        &[45, 52, 57, 60], // Am
        &[42, 50, 57, 62], // D
    ];
    for (b, chord) in piano_chords.iter().enumerate() {
        let base = b as u64 * bar;
        push_chord(&mut piano_notes, chord, base, 2 * q - 20, 74);
        push_chord(&mut piano_notes, chord, base + 2 * q, 2 * q - 30, 68);
    }
    let dawn_melody: [(u64, u64, u8, u8); 24] = [
        (0, q, 67, 86),
        (q, q, 71, 88),
        (2 * q, q + e, 74, 94),
        (3 * q + e, e, 76, 90),
        (bar, 2 * q, 74, 90),
        (bar + 2 * q, q, 71, 86),
        (bar + 3 * q, q, 69, 84),
        (2 * bar, q + e, 71, 90),
        (2 * bar + q + e, e, 74, 90),
        (2 * bar + 2 * q, 2 * q - 40, 79, 96),
        (3 * bar, q, 78, 92),
        (3 * bar + q, q, 74, 88),
        (3 * bar + 2 * q, 2 * q - 40, 71, 86),
        (4 * bar, q, 72, 90),
        (4 * bar + q, q, 74, 92),
        (4 * bar + 2 * q, q, 76, 96),
        (4 * bar + 3 * q, q, 79, 98),
        (5 * bar, 2 * q, 74, 92),
        (5 * bar + 2 * q, 2 * q - 40, 71, 88),
        (6 * bar, q, 72, 90),
        (6 * bar + q, q, 71, 86),
        (6 * bar + 2 * q, q, 69, 86),
        (6 * bar + 3 * q, q, 67, 84),
        (7 * bar, 4 * q - 40, 69, 88),
    ];
    for (start, dur, pitch, vel) in dawn_melody {
        piano_notes.push(mk_note(pitch, start, dur, vel));
    }

    // 丝绒弦乐群（渐强对位）
    let mut strings_notes = Vec::new();
    let string_layers: [&[u8]; 8] = [
        &[55, 62, 67],
        &[54, 62, 69],
        &[52, 59, 67],
        &[54, 59, 66],
        &[55, 64, 72],
        &[55, 62, 71],
        &[57, 64, 72],
        &[57, 66, 74],
    ];
    for (b, chord) in string_layers.iter().enumerate() {
        let vel = (62 + b * 3).min(86) as u8;
        push_chord(&mut strings_notes, chord, b as u64 * bar, bar - 20, vel);
    }

    // 清露竖琴上行分解
    let mut harp_notes = Vec::new();
    let harp_figs: [[u8; 4]; 8] = [
        [62, 67, 71, 74],
        [62, 66, 69, 74],
        [64, 67, 71, 76],
        [62, 66, 71, 74],
        [64, 67, 72, 76],
        [62, 67, 71, 79],
        [64, 69, 72, 76],
        [62, 66, 69, 74],
    ];
    for (b, fig) in harp_figs.iter().enumerate() {
        let base = b as u64 * bar;
        for (i, &p) in fig.iter().enumerate() {
            harp_notes.push(mk_note(p, base + i as u64 * e, e + 160, 70));
            harp_notes.push(mk_note(p, base + 2 * q + i as u64 * e, e + 160, 64));
        }
    }

    let now = Utc::now().to_rfc3339();
    let mut project = MidiProject {
        id: Uuid::new_v4().to_string(),
        name: "晨曦序曲 · G 大调".to_owned(),
        bpm: 96.0,
        time_sig_num: 4,
        time_sig_den: 4,
        ppq: DEFAULT_PPQ,
        scale_root: 7,
        scale_kind: "major".to_owned(),
        loop_enabled: true,
        loop_start_tick: 0,
        loop_end_tick: 8 * bar,
        tracks: vec![
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "晨光钢琴".to_owned(),
                instrument: SynthInstrument::MoonlightPiano,
                channel: 0,
                volume: 0.86,
                pan: -0.10,
                muted: false,
                solo: false,
                color_hex: "#fbbf24".to_owned(),
                notes: piano_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "日出弦乐".to_owned(),
                instrument: SynthInstrument::StringEnsemble,
                channel: 1,
                volume: 0.66,
                pan: 0.08,
                muted: false,
                solo: false,
                color_hex: "#34d399".to_owned(),
                notes: strings_notes,
            },
            MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: "清露竖琴".to_owned(),
                instrument: SynthInstrument::PluckHarp,
                channel: 2,
                volume: 0.68,
                pan: 0.25,
                muted: false,
                solo: false,
                color_hex: "#60a5fa".to_owned(),
                notes: harp_notes,
            },
        ],
        duration_ms: 0,
        beat_markers_ms: Vec::new(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    recompute_project_timing(&mut project);
    project
}

// ============================================================================
// MidiService（持久化 + 40 步 Undo/Redo + CRUD + 渲染 + SMF 导入导出）
// ============================================================================

pub struct MidiService {
    data_dir: PathBuf,
    db: Mutex<Connection>,
    history: Mutex<HashMap<String, MidiProjectHistory>>,
}

impl MidiService {
    pub fn open_at(data_dir: PathBuf) -> Result<Self, MidiServiceError> {
        let midi_dir = data_dir.join("midi");
        fs::create_dir_all(&midi_dir)?;
        let db_path = midi_dir.join("midi.sqlite3");
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            r#"PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS midi_projects (
               id TEXT PRIMARY KEY NOT NULL,
               name TEXT NOT NULL,
               doc_json TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
            "#,
        )?;
        Ok(Self {
            data_dir,
            db: Mutex::new(conn),
            history: Mutex::new(HashMap::new()),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, MidiServiceError> {
        self.db
            .lock()
            .map_err(|_| MidiServiceError::InvalidRequest("MIDI 数据库锁已损坏".into()))
    }

    fn history(&self) -> Result<MutexGuard<'_, HashMap<String, MidiProjectHistory>>, MidiServiceError> {
        self.history
            .lock()
            .map_err(|_| MidiServiceError::InvalidRequest("MIDI 历史栈锁已损坏".into()))
    }

    fn attach_history_meta(&self, project: &mut MidiProject) -> Result<(), MidiServiceError> {
        let history = self.history()?;
        let (undo_count, redo_count) = history
            .get(&project.id)
            .map(MidiProjectHistory::counts)
            .unwrap_or((0, 0));
        apply_history_counts(project, undo_count, redo_count);
        Ok(())
    }

    pub fn list_templates(&self) -> Vec<MidiTemplateInfo> {
        BUILTIN_TEMPLATES
            .iter()
            .map(|spec| {
                let sample = (spec.builder)();
                MidiTemplateInfo {
                    id: spec.id.to_owned(),
                    name: spec.name.to_owned(),
                    description: spec.description.to_owned(),
                    bpm: sample.bpm,
                    scale_label: spec.scale_label.to_owned(),
                    track_count: sample.tracks.len(),
                    duration_ms: sample.duration_ms,
                }
            })
            .collect()
    }

    pub fn list_projects(&self) -> Result<Vec<MidiProject>, MidiServiceError> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT id, name, doc_json, updated_at FROM midi_projects ORDER BY updated_at DESC, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let raw = rows.collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        drop(db);

        let mut projects = Vec::with_capacity(raw.len());
        for (id, name, doc_json, updated_at) in raw {
            let doc: MidiProjectDoc = serde_json::from_str(&doc_json)?;
            projects.push(doc.into_project(id, name, updated_at));
        }

        let history = self.history()?;
        for project in &mut projects {
            let (undo_count, redo_count) = history
                .get(&project.id)
                .map(MidiProjectHistory::counts)
                .unwrap_or((0, 0));
            apply_history_counts(project, undo_count, redo_count);
        }
        Ok(projects)
    }

    pub fn get_project(&self, id: &str) -> Result<MidiProject, MidiServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;
        drop(db);
        self.attach_history_meta(&mut project)?;
        Ok(project)
    }

    pub fn create_project(
        &self,
        req: MidiProjectCreateRequest,
    ) -> Result<MidiProject, MidiServiceError> {
        let now = Utc::now().to_rfc3339();
        let template_id = req
            .template_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut project = if let Some(tid) = template_id {
            let spec = BUILTIN_TEMPLATES
                .iter()
                .find(|t| t.id == tid)
                .ok_or_else(|| {
                    MidiServiceError::InvalidRequest(format!("未知 MIDI 模板: {tid}"))
                })?;
            let mut tpl = (spec.builder)();
            tpl.id = Uuid::new_v4().to_string();
            tpl.created_at = now.clone();
            tpl.updated_at = now.clone();
            if !req.name.trim().is_empty() {
                tpl.name = validate_project_name(&req.name)?;
            }
            if let Some(bpm) = req.bpm {
                tpl.bpm = validate_bpm(bpm)?;
            }
            tpl
        } else {
            let name = if req.name.trim().is_empty() {
                "未命名编曲".to_owned()
            } else {
                validate_project_name(&req.name)?
            };
            let bpm = match req.bpm {
                Some(v) => validate_bpm(v)?,
                None => default_bpm(),
            };
            let bar_ticks = ticks_per_bar(DEFAULT_PPQ, 4, 4);
            MidiProject {
                id: Uuid::new_v4().to_string(),
                name,
                bpm,
                time_sig_num: 4,
                time_sig_den: 4,
                ppq: DEFAULT_PPQ,
                scale_root: 0,
                scale_kind: default_scale_kind(),
                loop_enabled: true,
                loop_start_tick: 0,
                loop_end_tick: bar_ticks * DEFAULT_MIN_BARS,
                tracks: vec![MidiTrack {
                    id: Uuid::new_v4().to_string(),
                    name: SynthInstrument::MoonlightPiano.display_name().to_owned(),
                    instrument: SynthInstrument::MoonlightPiano,
                    channel: 0,
                    volume: default_track_vol(),
                    pan: 0.0,
                    muted: false,
                    solo: false,
                    color_hex: default_track_color(),
                    notes: Vec::new(),
                }],
                duration_ms: 0,
                beat_markers_ms: Vec::new(),
                can_undo: false,
                can_redo: false,
                undo_count: 0,
                redo_count: 0,
                created_at: now.clone(),
                updated_at: now,
            }
        };

        validate_and_normalize_tracks(&mut project.tracks)?;
        recompute_project_timing(&mut project);

        let doc = MidiProjectDoc::from_project(&project);
        let encoded = serde_json::to_string(&doc)?;
        let db = self.db()?;
        db.execute(
            "INSERT INTO midi_projects(id, name, doc_json, updated_at) VALUES(?1, ?2, ?3, ?4)",
            params![project.id, project.name, encoded, project.updated_at],
        )?;
        drop(db);

        self.attach_history_meta(&mut project)?;
        Ok(project)
    }

    pub fn save_project(
        &self,
        id: &str,
        update: MidiProjectUpdateRequest,
    ) -> Result<MidiProject, MidiServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;
        let before = MidiSnapshot::from_project(&project);

        if let Some(name) = update.name {
            project.name = validate_project_name(&name)?;
        }
        if let Some(bpm) = update.bpm {
            project.bpm = validate_bpm(bpm)?;
        }
        let next_num = update.time_sig_num.unwrap_or(project.time_sig_num);
        let next_den = update.time_sig_den.unwrap_or(project.time_sig_den);
        let (num, den) = validate_time_sig(next_num, next_den)?;
        project.time_sig_num = num;
        project.time_sig_den = den;

        if let Some(root) = update.scale_root {
            project.scale_root = validate_scale_root(root)?;
        }
        if let Some(kind) = update.scale_kind {
            project.scale_kind = validate_scale_kind(&kind)?;
        }
        if let Some(enabled) = update.loop_enabled {
            project.loop_enabled = enabled;
        }
        let next_loop_start = update.loop_start_tick.unwrap_or(project.loop_start_tick);
        let next_loop_end = update.loop_end_tick.unwrap_or(project.loop_end_tick);
        validate_loop_range(next_loop_start, next_loop_end)?;
        project.loop_start_tick = next_loop_start;
        project.loop_end_tick = next_loop_end;

        if let Some(mut tracks) = update.tracks {
            validate_and_normalize_tracks(&mut tracks)?;
            project.tracks = tracks;
        }

        project.updated_at = Utc::now().to_rfc3339();
        recompute_project_timing(&mut project);
        persist_project_to_db(&db, &project)?;
        drop(db);

        let mut history = self.history()?;
        let entry = history.entry(project.id.clone()).or_default();
        entry.push_undo(before);
        let (undo_count, redo_count) = entry.counts();
        apply_history_counts(&mut project, undo_count, redo_count);
        Ok(project)
    }

    pub fn edit_project(
        &self,
        id: &str,
        edit: MidiEdit,
    ) -> Result<MidiProject, MidiServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;
        let before = MidiSnapshot::from_project(&project);

        match edit {
            MidiEdit::SetMeta {
                name,
                bpm,
                time_sig_num,
                time_sig_den,
                scale_root,
                scale_kind,
                loop_enabled,
                loop_start_tick,
                loop_end_tick,
            } => {
                if let Some(name) = name {
                    project.name = validate_project_name(&name)?;
                }
                if let Some(bpm) = bpm {
                    project.bpm = validate_bpm(bpm)?;
                }
                let next_num = time_sig_num.unwrap_or(project.time_sig_num);
                let next_den = time_sig_den.unwrap_or(project.time_sig_den);
                let (num, den) = validate_time_sig(next_num, next_den)?;
                project.time_sig_num = num;
                project.time_sig_den = den;
                if let Some(root) = scale_root {
                    project.scale_root = validate_scale_root(root)?;
                }
                if let Some(kind) = scale_kind {
                    project.scale_kind = validate_scale_kind(&kind)?;
                }
                if let Some(enabled) = loop_enabled {
                    project.loop_enabled = enabled;
                }
                let next_start = loop_start_tick.unwrap_or(project.loop_start_tick);
                let next_end = loop_end_tick.unwrap_or(project.loop_end_tick);
                validate_loop_range(next_start, next_end)?;
                project.loop_start_tick = next_start;
                project.loop_end_tick = next_end;
            }
            MidiEdit::AddTrack { mut track } => {
                if project.tracks.len() >= MAX_TRACKS {
                    return Err(MidiServiceError::InvalidRequest(format!(
                        "轨道总数不能超过 {MAX_TRACKS}"
                    )));
                }
                let idx = project.tracks.len();
                validate_and_normalize_track(&mut track, idx)?;
                if project.tracks.iter().any(|t| t.id == track.id) {
                    return Err(MidiServiceError::InvalidRequest(format!(
                        "轨道 ID 已存在: {}",
                        track.id
                    )));
                }
                let existing_total: usize = project.tracks.iter().map(|t| t.notes.len()).sum();
                if existing_total.saturating_add(track.notes.len()) > MAX_TOTAL_NOTES {
                    return Err(MidiServiceError::InvalidRequest(format!(
                        "工程总音符数量不能超过 {MAX_TOTAL_NOTES}"
                    )));
                }
                project.tracks.push(track);
            }
            MidiEdit::UpdateTrack {
                track_id,
                name,
                instrument,
                volume,
                pan,
                muted,
                solo,
                color_hex,
            } => {
                let track = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| MidiServiceError::NotFound(format!("未找到轨道: {track_id}")))?;
                if let Some(name) = name {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        return Err(MidiServiceError::InvalidRequest("轨道名称不能为空".into()));
                    }
                    if trimmed.chars().count() > MAX_TRACK_NAME_CHARS {
                        return Err(MidiServiceError::InvalidRequest(format!(
                            "轨道名称长度不能超过 {MAX_TRACK_NAME_CHARS} 个字符"
                        )));
                    }
                    track.name = trimmed.to_owned();
                }
                if let Some(instrument) = instrument {
                    track.instrument = instrument;
                    if instrument == SynthInstrument::DrumKit {
                        track.channel = DRUM_CHANNEL;
                    } else if track.channel == DRUM_CHANNEL {
                        track.channel = 0;
                    }
                }
                if let Some(volume) = volume {
                    track.volume = validate_track_volume(volume)?;
                }
                if let Some(pan) = pan {
                    track.pan = validate_track_pan(pan)?;
                }
                if let Some(muted) = muted {
                    track.muted = muted;
                }
                if let Some(solo) = solo {
                    track.solo = solo;
                }
                if let Some(color_hex) = color_hex {
                    let trimmed = color_hex.trim();
                    if trimmed.is_empty() {
                        return Err(MidiServiceError::InvalidRequest("轨道颜色不能为空".into()));
                    }
                    track.color_hex = trimmed.to_owned();
                }
            }
            MidiEdit::RemoveTrack { track_id } => {
                let before_len = project.tracks.len();
                project.tracks.retain(|t| t.id != track_id);
                if project.tracks.len() == before_len {
                    return Err(MidiServiceError::NotFound(format!("未找到轨道: {track_id}")));
                }
            }
            MidiEdit::AddNotes { track_id, mut notes } => {
                let existing_total: usize = project.tracks.iter().map(|t| t.notes.len()).sum();
                if existing_total.saturating_add(notes.len()) > MAX_TOTAL_NOTES {
                    return Err(MidiServiceError::InvalidRequest(format!(
                        "工程总音符数量不能超过 {MAX_TOTAL_NOTES}"
                    )));
                }
                let track = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| MidiServiceError::NotFound(format!("未找到轨道: {track_id}")))?;
                if track.notes.len().saturating_add(notes.len()) > MAX_NOTES_PER_TRACK {
                    return Err(MidiServiceError::InvalidRequest(format!(
                        "单轨音符数量不能超过 {MAX_NOTES_PER_TRACK}"
                    )));
                }
                let mut existing_ids: HashSet<String> =
                    track.notes.iter().map(|n| n.id.clone()).collect();
                for note in &mut notes {
                    validate_and_normalize_note(note)?;
                    if !existing_ids.insert(note.id.clone()) {
                        note.id = Uuid::new_v4().to_string();
                        existing_ids.insert(note.id.clone());
                    }
                }
                track.notes.extend(notes);
                track
                    .notes
                    .sort_by_key(|note| (note.start_tick, note.pitch, note.duration_tick));
            }
            MidiEdit::UpdateNote { track_id, mut note } => {
                if note.id.trim().is_empty() {
                    return Err(MidiServiceError::InvalidRequest(
                        "更新音符必须提供 note.id".into(),
                    ));
                }
                validate_and_normalize_note(&mut note)?;
                let track = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| MidiServiceError::NotFound(format!("未找到轨道: {track_id}")))?;
                let slot = track
                    .notes
                    .iter_mut()
                    .find(|n| n.id == note.id)
                    .ok_or_else(|| {
                        MidiServiceError::NotFound(format!("未找到音符: {}", note.id))
                    })?;
                *slot = note;
                track
                    .notes
                    .sort_by_key(|n| (n.start_tick, n.pitch, n.duration_tick));
            }
            MidiEdit::RemoveNotes { track_id, note_ids } => {
                let track = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| MidiServiceError::NotFound(format!("未找到轨道: {track_id}")))?;
                let target: HashSet<&str> = note_ids.iter().map(String::as_str).collect();
                track.notes.retain(|n| !target.contains(n.id.as_str()));
            }
            MidiEdit::ClearTrack { track_id } => {
                let track = project
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| MidiServiceError::NotFound(format!("未找到轨道: {track_id}")))?;
                track.notes.clear();
            }
            MidiEdit::ReplaceTracks { mut tracks } => {
                validate_and_normalize_tracks(&mut tracks)?;
                project.tracks = tracks;
            }
        }

        project.updated_at = Utc::now().to_rfc3339();
        recompute_project_timing(&mut project);
        persist_project_to_db(&db, &project)?;
        drop(db);

        let mut history = self.history()?;
        let entry = history.entry(project.id.clone()).or_default();
        entry.push_undo(before);
        let (undo_count, redo_count) = entry.counts();
        apply_history_counts(&mut project, undo_count, redo_count);
        Ok(project)
    }

    pub fn delete_project(&self, id: &str) -> Result<bool, MidiServiceError> {
        let db = self.db()?;
        let changed = db.execute("DELETE FROM midi_projects WHERE id = ?1", [id])?;
        drop(db);
        if changed > 0 {
            if let Ok(mut history) = self.history.lock() {
                history.remove(id);
            }
        }
        Ok(changed > 0)
    }

    pub fn undo_project(&self, id: &str) -> Result<MidiProject, MidiServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;
        let current = MidiSnapshot::from_project(&project);

        let target = {
            let history = self.history()?;
            history
                .get(id)
                .and_then(MidiProjectHistory::peek_undo)
                .cloned()
        }
        .ok_or_else(|| {
            MidiServiceError::InvalidRequest("当前没有可撤回的编曲记录".into())
        })?;

        target.apply_to(&mut project);
        project.updated_at = Utc::now().to_rfc3339();
        persist_project_to_db(&db, &project)?;
        drop(db);

        let mut history = self.history()?;
        let entry = history.entry(project.id.clone()).or_default();
        entry.commit_undo(current);
        let (undo_count, redo_count) = entry.counts();
        apply_history_counts(&mut project, undo_count, redo_count);
        Ok(project)
    }

    pub fn redo_project(&self, id: &str) -> Result<MidiProject, MidiServiceError> {
        let db = self.db()?;
        let mut project = load_project_from_db(&db, id)?;
        let current = MidiSnapshot::from_project(&project);

        let target = {
            let history = self.history()?;
            history
                .get(id)
                .and_then(MidiProjectHistory::peek_redo)
                .cloned()
        }
        .ok_or_else(|| {
            MidiServiceError::InvalidRequest("当前没有可恢复的编曲记录".into())
        })?;

        target.apply_to(&mut project);
        project.updated_at = Utc::now().to_rfc3339();
        persist_project_to_db(&db, &project)?;
        drop(db);

        let mut history = self.history()?;
        let entry = history.entry(project.id.clone()).or_default();
        entry.commit_redo(current);
        let (undo_count, redo_count) = entry.counts();
        apply_history_counts(&mut project, undo_count, redo_count);
        Ok(project)
    }

    pub fn render_wav(&self, id: &str) -> Result<RenderedMidiAudio, MidiServiceError> {
        let project = self.get_project(id)?;
        Ok(render_project_to_wav(&project))
    }

    pub fn export_smf(&self, id: &str) -> Result<Vec<u8>, MidiServiceError> {
        let project = self.get_project(id)?;
        encode_project_smf(&project)
    }

    pub fn import_smf(
        &self,
        name: Option<String>,
        bytes: &[u8],
    ) -> Result<MidiProject, MidiServiceError> {
        let mut project = decode_smf_to_project(name, bytes)?;
        validate_and_normalize_tracks(&mut project.tracks)?;
        recompute_project_timing(&mut project);

        let doc = MidiProjectDoc::from_project(&project);
        let encoded = serde_json::to_string(&doc)?;
        let db = self.db()?;
        db.execute(
            "INSERT INTO midi_projects(id, name, doc_json, updated_at) VALUES(?1, ?2, ?3, ?4)",
            params![project.id, project.name, encoded, project.updated_at],
        )?;
        drop(db);

        self.attach_history_meta(&mut project)?;
        Ok(project)
    }
}

fn load_project_from_db(db: &Connection, id: &str) -> Result<MidiProject, MidiServiceError> {
    let row = db
        .query_row(
            "SELECT id, name, doc_json, updated_at FROM midi_projects WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((id, name, doc_json, updated_at)) = row else {
        return Err(MidiServiceError::NotFound(format!("未找到 MIDI 工程: {id}")));
    };
    let doc: MidiProjectDoc = serde_json::from_str(&doc_json)?;
    Ok(doc.into_project(id, name, updated_at))
}

fn persist_project_to_db(db: &Connection, project: &MidiProject) -> Result<(), MidiServiceError> {
    let doc = MidiProjectDoc::from_project(project);
    let encoded = serde_json::to_string(&doc)?;
    let changed = db.execute(
        "UPDATE midi_projects SET name = ?2, doc_json = ?3, updated_at = ?4 WHERE id = ?1",
        params![project.id, project.name, encoded, project.updated_at],
    )?;
    if changed == 0 {
        return Err(MidiServiceError::NotFound(format!(
            "未找到 MIDI 工程: {}",
            project.id
        )));
    }
    Ok(())
}

// ============================================================================
// 纯 Rust 零依赖 48kHz 立体声合成器
// ============================================================================

struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    #[inline]
    fn next_f64(&mut self) -> f64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        // 映射到 [-1.0, 1.0]
        ((x >> 11) as f64 / ((1u64 << 53) as f64)) * 2.0 - 1.0
    }
}

struct DampedComb {
    buf: Vec<f32>,
    idx: usize,
    filter_store: f32,
    feedback: f32,
    damp1: f32,
    damp2: f32,
}

impl DampedComb {
    fn new(delay_samples: usize, feedback: f32, damp: f32) -> Self {
        Self {
            buf: vec![0.0; delay_samples.max(1)],
            idx: 0,
            filter_store: 0.0,
            feedback,
            damp1: damp,
            damp2: 1.0 - damp,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let out = self.buf[self.idx];
        self.filter_store = out * self.damp2 + self.filter_store * self.damp1;
        self.buf[self.idx] = input + self.filter_store * self.feedback;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

struct AllpassFilter {
    buf: Vec<f32>,
    idx: usize,
    feedback: f32,
}

impl AllpassFilter {
    fn new(delay_samples: usize, feedback: f32) -> Self {
        Self {
            buf: vec![0.0; delay_samples.max(1)],
            idx: 0,
            feedback,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let out = -input + delayed;
        self.buf[self.idx] = input + delayed * self.feedback;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

struct StereoReverb {
    combs_l: [DampedComb; 4],
    combs_r: [DampedComb; 4],
    allpass_l: [AllpassFilter; 2],
    allpass_r: [AllpassFilter; 2],
}

impl StereoReverb {
    fn new() -> Self {
        let fb = 0.75;
        let damp = 0.36;
        Self {
            combs_l: [
                DampedComb::new(1217, fb, damp),
                DampedComb::new(1361, fb, damp),
                DampedComb::new(1489, fb, damp),
                DampedComb::new(1607, fb, damp),
            ],
            combs_r: [
                DampedComb::new(1249, fb, damp),
                DampedComb::new(1381, fb, damp),
                DampedComb::new(1511, fb, damp),
                DampedComb::new(1637, fb, damp),
            ],
            allpass_l: [AllpassFilter::new(241, 0.5), AllpassFilter::new(563, 0.5)],
            allpass_r: [AllpassFilter::new(263, 0.5), AllpassFilter::new(587, 0.5)],
        }
    }

    #[inline]
    fn process_stereo(&mut self, in_l: f32, in_r: f32) -> (f32, f32) {
        let mono_l = in_l * 0.72 + in_r * 0.28;
        let mono_r = in_r * 0.72 + in_l * 0.28;
        let mut acc_l = 0.0f32;
        let mut acc_r = 0.0f32;
        for c in &mut self.combs_l {
            acc_l += c.process(mono_l);
        }
        for c in &mut self.combs_r {
            acc_r += c.process(mono_r);
        }
        acc_l *= 0.25;
        acc_r *= 0.25;
        for ap in &mut self.allpass_l {
            acc_l = ap.process(acc_l);
        }
        for ap in &mut self.allpass_r {
            acc_r = ap.process(acc_r);
        }
        (acc_l, acc_r)
    }
}

#[inline]
fn midi_pitch_to_hz(pitch: u8) -> f64 {
    440.0 * 2.0_f64.powf((pitch as f64 - 69.0) / 12.0)
}

#[inline]
fn constant_power_pan(pan: f32) -> (f32, f32) {
    let theta = ((pan.clamp(-1.0, 1.0) + 1.0) * 0.25 * std::f32::consts::PI) as f64;
    (theta.cos() as f32, theta.sin() as f32)
}

pub fn render_project_to_wav(project: &MidiProject) -> RenderedMidiAudio {
    let mut normalized = project.clone();
    recompute_project_timing(&mut normalized);

    let sr = SYNTH_SAMPLE_RATE;
    let total_samples = (((normalized.duration_ms as f64) * (sr as f64)) / 1000.0)
        .ceil()
        .max(1.0) as usize;

    let mut dry_l = vec![0.0f32; total_samples];
    let mut dry_r = vec![0.0f32; total_samples];
    let mut rev_in_l = vec![0.0f32; total_samples];
    let mut rev_in_r = vec![0.0f32; total_samples];

    let any_solo = normalized.tracks.iter().any(|t| t.solo);
    let bpm = if normalized.bpm.is_finite() {
        normalized.bpm.clamp(MIN_BPM, MAX_BPM)
    } else {
        default_bpm()
    };
    let ppq = normalized.ppq.max(1);

    for track in &normalized.tracks {
        let active = if any_solo {
            track.solo && !track.muted
        } else {
            !track.muted
        };
        if !active || track.notes.is_empty() {
            continue;
        }
        let vol = track.volume.clamp(0.0, 2.0);
        if vol <= 0.0001 {
            continue;
        }
        let (pan_l, pan_r) = constant_power_pan(track.pan);
        let rev_send = track.instrument.reverb_send();

        for note in &track.notes {
            render_single_note_into_mix(
                track.instrument,
                note,
                bpm,
                ppq,
                sr,
                vol,
                pan_l,
                pan_r,
                rev_send,
                &mut dry_l,
                &mut dry_r,
                &mut rev_in_l,
                &mut rev_in_r,
            );
        }
    }

    let wav_bytes = finalize_mix_to_wav(&mut dry_l, &mut dry_r, &rev_in_l, &rev_in_r, sr);

    RenderedMidiAudio {
        wav_bytes,
        sample_rate: sr,
        channels: SYNTH_CHANNELS,
        duration_ms: normalized.duration_ms,
        beat_markers_ms: normalized.beat_markers_ms,
    }
}

/// 单音或和弦快捷预览合成辅助函数（纯内存零磁盘，便于试听与单测验证）。
pub fn render_notes_preview_wav(
    instrument: SynthInstrument,
    notes: &[MidiNote],
    bpm: f32,
    ppq: u16,
) -> RenderedMidiAudio {
    let safe_bpm = if bpm.is_finite() {
        bpm.clamp(MIN_BPM, MAX_BPM)
    } else {
        default_bpm()
    };
    let safe_ppq = ppq.max(1);
    let max_end_tick = notes
        .iter()
        .map(|n| n.start_tick.saturating_add(n.duration_tick))
        .max()
        .unwrap_or(safe_ppq as u64);
    let duration_ms = ((tick_to_ms(max_end_tick, safe_bpm, safe_ppq).ceil() as u64)
        .saturating_add(RELEASE_TAIL_MS))
    .clamp(300, MAX_RENDER_DURATION_MS);

    let sr = SYNTH_SAMPLE_RATE;
    let total_samples = (((duration_ms as f64) * (sr as f64)) / 1000.0).ceil() as usize;
    let mut dry_l = vec![0.0f32; total_samples];
    let mut dry_r = vec![0.0f32; total_samples];
    let mut rev_in_l = vec![0.0f32; total_samples];
    let mut rev_in_r = vec![0.0f32; total_samples];
    let (pan_l, pan_r) = constant_power_pan(0.0);
    let rev_send = instrument.reverb_send();

    for note in notes {
        render_single_note_into_mix(
            instrument,
            note,
            safe_bpm,
            safe_ppq,
            sr,
            0.9,
            pan_l,
            pan_r,
            rev_send,
            &mut dry_l,
            &mut dry_r,
            &mut rev_in_l,
            &mut rev_in_r,
        );
    }

    let wav_bytes = finalize_mix_to_wav(&mut dry_l, &mut dry_r, &rev_in_l, &rev_in_r, sr);
    let beat_ms = 60_000.0 / (safe_bpm as f64);
    let mut beat_markers_ms = Vec::new();
    let mut k = 0u64;
    loop {
        let t = (k as f64 * beat_ms).round() as u64;
        if t >= duration_ms {
            break;
        }
        beat_markers_ms.push(t);
        k += 1;
    }

    RenderedMidiAudio {
        wav_bytes,
        sample_rate: sr,
        channels: SYNTH_CHANNELS,
        duration_ms,
        beat_markers_ms,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_single_note_into_mix(
    instrument: SynthInstrument,
    note: &MidiNote,
    bpm: f32,
    ppq: u16,
    sr: u32,
    track_vol: f32,
    pan_l: f32,
    pan_r: f32,
    rev_send: f32,
    dry_l: &mut [f32],
    dry_r: &mut [f32],
    rev_in_l: &mut [f32],
    rev_in_r: &mut [f32],
) {
    let total_samples = dry_l.len();
    let start_sec = tick_to_ms(note.start_tick, bpm, ppq) / 1000.0;
    let note_dur_sec = (tick_to_ms(note.duration_tick.max(1), bpm, ppq) / 1000.0).max(0.02);
    let start_idx = (start_sec * sr as f64).round() as usize;
    if start_idx >= total_samples {
        return;
    }

    let vel = ((note.velocity.clamp(1, 127) as f64) / 127.0).powf(1.35);
    let gain = (vel as f32) * track_vol;

    let release_sec = match instrument {
        SynthInstrument::MoonlightPiano => 0.30,
        SynthInstrument::CelestaBox => 0.45,
        SynthInstrument::WarmPad => 0.56,
        SynthInstrument::ElectricPiano => 0.28,
        SynthInstrument::PluckHarp => 0.46,
        SynthInstrument::SynthBass => 0.09,
        SynthInstrument::StringEnsemble => 0.38,
        SynthInstrument::DrumKit => 0.85,
    };

    let render_sec = if instrument == SynthInstrument::DrumKit {
        release_sec
    } else {
        note_dur_sec + release_sec
    };
    let max_len = ((render_sec * sr as f64).ceil() as usize).min(total_samples - start_idx);
    if max_len == 0 {
        return;
    }

    let sr_f = sr as f64;
    let nyquist = sr_f * 0.46;
    let f0 = midi_pitch_to_hz(note.pitch.min(127));
    let mut rng = XorShift64::new(
        (note.pitch as u64 + 1)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ note.start_tick.wrapping_mul(0xBF58_476D_1CE4_E5B9),
    );

    match instrument {
        SynthInstrument::MoonlightPiano => {
            // 按音高轻微自然立体声展开（低音稍左、高音稍右）
            let key_spread = ((note.pitch as f32 - 60.0) / 48.0).clamp(-0.25, 0.25);
            let (kl, kr) = constant_power_pan(key_spread);
            let gl = gain * (pan_l * 0.82 + kl * 0.18) * 0.44;
            let gr = gain * (pan_r * 0.82 + kr * 0.18) * 0.44;

            let brightness = 0.55 + 0.45 * vel;
            let pitch_decay_scale = 0.8 + ((note.pitch as f64 - 48.0).max(0.0) / 36.0) * 1.1;
            let harmonics: [(f64, f64, f64); 6] = [
                (1.0, 1.00, 1.35 * pitch_decay_scale),
                (2.0, 0.46 * brightness, 2.2 * pitch_decay_scale),
                (3.0, 0.24 * brightness, 3.4 * pitch_decay_scale),
                (4.0, 0.13 * brightness, 4.8 * pitch_decay_scale),
                (5.0, 0.065 * brightness, 6.4 * pitch_decay_scale),
                (6.0, 0.032 * brightness, 8.2 * pitch_decay_scale),
            ];
            let mut lp_hammer = 0.0f64;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / 0.0045).min(1.0);
                let rel = if t > note_dur_sec {
                    let rt = (t - note_dur_sec) / release_sec;
                    (-rt * 5.2).exp()
                } else {
                    1.0
                };
                let mut s_l = 0.0f64;
                let mut s_r = 0.0f64;
                for &(k, amp, decay) in &harmonics {
                    // 琴弦微非谐性增强真钢琴质感
                    let fk = f0 * k * (1.0 + 0.00016 * k * k);
                    if fk >= nyquist {
                        continue;
                    }
                    let h_env = (-t * decay).exp();
                    let phase_l = 2.0 * PI * fk * t;
                    let phase_r = 2.0 * PI * (fk * 1.00045) * t + 0.12 * k;
                    s_l += phase_l.sin() * amp * h_env;
                    s_r += phase_r.sin() * amp * h_env;
                }
                // 柔和琴槌敲击瞬态
                if t < 0.012 {
                    let n = rng.next_f64();
                    lp_hammer = lp_hammer * 0.72 + n * 0.28;
                    let h_burst = lp_hammer * (-t * 280.0).exp() * 0.22 * brightness;
                    s_l += h_burst;
                    s_r += h_burst;
                }
                let env = atk * rel;
                let out_l = (s_l * env) as f32 * gl;
                let out_r = (s_r * env) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::CelestaBox => {
            let gl = gain * pan_l * 0.40;
            let gr = gain * pan_r * 0.40;
            // 金属音片横向振动模态比：1 : 2.756 : 5.404
            let partials: [(f64, f64, f64); 4] = [
                (1.0, 1.00, 1.9),
                (2.756, 0.38, 6.2),
                (5.404, 0.16, 13.5),
                (8.93, 0.05, 22.0),
            ];
            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / 0.0022).min(1.0);
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 3.8).exp()
                } else {
                    1.0
                };
                let mut s_l = 0.0f64;
                let mut s_r = 0.0f64;
                for &(ratio, amp, dec) in &partials {
                    let fk = f0 * ratio;
                    if fk >= nyquist {
                        continue;
                    }
                    let p_env = (-t * dec).exp();
                    s_l += (2.0 * PI * fk * 1.0006 * t).sin() * amp * p_env;
                    s_r += (2.0 * PI * fk * 0.9994 * t + 0.25).sin() * amp * p_env;
                }
                if t < 0.004 {
                    let tine = rng.next_f64() * (-t * 700.0).exp() * 0.12;
                    s_l += tine;
                    s_r += tine;
                }
                let env = atk * rel;
                let out_l = (s_l * env) as f32 * gl;
                let out_r = (s_r * env) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::WarmPad => {
            let gl = gain * pan_l * 0.34;
            let gr = gain * pan_r * 0.34;
            let atk_sec = (note_dur_sec * 0.32).clamp(0.06, 0.24);
            let detune_a = 2.0_f64.powf(7.0 / 1200.0);
            let detune_b = 2.0_f64.powf(-7.0 / 1200.0);
            let mut lp_l = 0.0f64;
            let mut lp_r = 0.0f64;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / atk_sec).min(1.0);
                let atk_smooth = atk * atk * (3.0 - 2.0 * atk);
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 4.5).exp()
                } else {
                    1.0
                };
                let mut raw_l = 0.0f64;
                let mut raw_r = 0.0f64;
                for h in 1..=6u32 {
                    let hf = h as f64;
                    let amp = if h == 1 {
                        0.72
                    } else {
                        0.52 / (hf * hf.sqrt())
                    };
                    let fa = f0 * detune_a * hf;
                    let fb = f0 * detune_b * hf;
                    if fa < nyquist {
                        raw_l += (2.0 * PI * fa * t).sin() * amp;
                        raw_r += (2.0 * PI * fa * t + 0.6).sin() * amp * 0.55;
                    }
                    if fb < nyquist {
                        raw_r += (2.0 * PI * fb * t + 0.3).sin() * amp;
                        raw_l += (2.0 * PI * fb * t + 1.1).sin() * amp * 0.55;
                    }
                }
                // 呼吸式温暖低通滤波
                let cutoff = 720.0 + 980.0 * atk_smooth + 240.0 * (2.0 * PI * 0.28 * t).sin();
                let alpha = (2.0 * PI * cutoff / (2.0 * PI * cutoff + sr_f)).clamp(0.01, 0.45);
                lp_l += alpha * (raw_l - lp_l);
                lp_r += alpha * (raw_r - lp_r);

                let env = atk_smooth * rel;
                let out_l = (lp_l * env) as f32 * gl;
                let out_r = (lp_r * env) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::ElectricPiano => {
            let gl = gain * pan_l * 0.42;
            let gr = gain * pan_r * 0.42;
            let fm_mod_index = 1.65 * (0.4 + 0.6 * vel);
            let tine_freq = f0 * 14.0;
            let body_mod_freq = f0 * 2.0;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / 0.003).min(1.0);
                let body_decay = (-t * 1.45).exp();
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 5.0).exp()
                } else {
                    1.0
                };

                // Rhodes FM 钟声起音 + 温暖本体
                let mod_body = (2.0 * PI * body_mod_freq * t).sin() * fm_mod_index * (-t * 4.5).exp();
                let tine = if tine_freq < nyquist {
                    (2.0 * PI * tine_freq * t).sin() * 0.34 * (-t * 42.0).exp() * vel
                } else {
                    0.0
                };
                let carrier = (2.0 * PI * f0 * t + mod_body).sin() * body_decay;
                let warmth = if f0 * 2.0 < nyquist {
                    (2.0 * PI * f0 * 2.0 * t).sin() * 0.16 * (-t * 2.6).exp()
                } else {
                    0.0
                };

                // 立体声轻柔颤音（Auto-Pan Rhodes 灵魂）
                let trem = (2.0 * PI * 4.4 * t).sin();
                let trem_l = 0.88 + 0.12 * trem;
                let trem_r = 0.88 - 0.12 * trem;

                let sig = (carrier + warmth + tine) * atk * rel;
                let out_l = (sig * trem_l) as f32 * gl;
                let out_r = (sig * trem_r) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::PluckHarp => {
            let gl = gain * pan_l * 0.44;
            let gr = gain * pan_r * 0.44;
            let bright = 0.5 + 0.5 * vel;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / 0.002).min(1.0);
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 3.8).exp()
                } else {
                    1.0
                };
                let mut sig = 0.0f64;
                for h in 1..=8u32 {
                    let hf = h as f64;
                    let fk = f0 * hf;
                    if fk >= nyquist {
                        continue;
                    }
                    let amp = bright / hf.powf(1.32);
                    let decay = 1.65 + (hf - 1.0) * 2.35;
                    sig += (2.0 * PI * fk * t).sin() * amp * (-t * decay).exp();
                }
                if t < 0.005 {
                    sig += rng.next_f64() * (-t * 500.0).exp() * 0.14 * bright;
                }
                let env = atk * rel;
                let out_l = (sig * env) as f32 * gl;
                let out_r = (sig * env) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::SynthBass => {
            let gl = gain * pan_l * 0.50;
            let gr = gain * pan_r * 0.50;
            let mut lp = 0.0f64;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / 0.004).min(1.0);
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 6.0).exp()
                } else {
                    1.0
                };
                // 扎实基频 + 温和子八度 + 锯齿低频泛音
                let mut raw = (2.0 * PI * f0 * t).sin() * 0.85;
                if f0 * 0.5 >= 28.0 {
                    raw += (2.0 * PI * f0 * 0.5 * t).sin() * 0.28;
                }
                for h in 2..=6u32 {
                    let hf = h as f64;
                    if f0 * hf < nyquist {
                        raw += (2.0 * PI * f0 * hf * t).sin() * (0.48 / hf);
                    }
                }
                // 动态低通滤波包络产生弹润低频起音
                let filter_env = (-t * 14.0).exp();
                let cutoff = 340.0 + (1550.0 * vel) * filter_env;
                let alpha = (2.0 * PI * cutoff / (2.0 * PI * cutoff + sr_f)).clamp(0.015, 0.55);
                lp += alpha * (raw - lp);

                let sig = (lp * 1.15).tanh() * atk * rel;
                let out_l = sig as f32 * gl;
                let out_r = sig as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::StringEnsemble => {
            let gl = gain * pan_l * 0.34;
            let gr = gain * pan_r * 0.34;
            let atk_sec = (note_dur_sec * 0.26).clamp(0.05, 0.17);
            let ratios = [
                2.0_f64.powf(-9.0 / 1200.0),
                1.0,
                2.0_f64.powf(10.0 / 1200.0),
            ];
            let mut lp_l = 0.0f64;
            let mut lp_r = 0.0f64;

            for i in 0..max_len {
                let t = i as f64 / sr_f;
                let atk = (t / atk_sec).min(1.0);
                let atk_curve = atk * atk * (3.0 - 2.0 * atk);
                let rel = if t > note_dur_sec {
                    (-((t - note_dur_sec) / release_sec) * 4.5).exp()
                } else {
                    1.0
                };
                // 渐入式自然弓弦揉弦
                let vib_depth = ((t - 0.10).max(0.0) / 0.25).min(1.0) * 0.0042;
                let vib = 1.0 + vib_depth * (2.0 * PI * 5.2 * t).sin();

                let mut v = [0.0f64; 3];
                for (vi, &ratio) in ratios.iter().enumerate() {
                    let base_f = f0 * ratio * vib;
                    let mut sum = 0.0f64;
                    for h in 1..=7u32 {
                        let hf = h as f64;
                        if base_f * hf >= nyquist {
                            continue;
                        }
                        let phase_off = (vi as f64) * 1.13 + hf * 0.17;
                        sum += (2.0 * PI * base_f * hf * t + phase_off).sin() / hf.powf(1.18);
                    }
                    v[vi] = sum;
                }
                let raw_l = v[0] * 0.72 + v[1] * 0.58 + v[2] * 0.26;
                let raw_r = v[0] * 0.26 + v[1] * 0.58 + v[2] * 0.72;

                let cutoff = 1650.0 + 1150.0 * vel;
                let alpha = (2.0 * PI * cutoff / (2.0 * PI * cutoff + sr_f)).clamp(0.02, 0.52);
                lp_l += alpha * (raw_l - lp_l);
                lp_r += alpha * (raw_r - lp_r);

                let env = atk_curve * rel;
                let out_l = (lp_l * env) as f32 * gl;
                let out_r = (lp_r * env) as f32 * gr;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * rev_send;
                rev_in_r[idx] += out_r * rev_send;
            }
        }
        SynthInstrument::DrumKit => {
            render_drum_hit(
                note.pitch,
                start_idx,
                max_len,
                sr_f,
                gain,
                pan_l,
                pan_r,
                rev_send,
                &mut rng,
                dry_l,
                dry_r,
                rev_in_l,
                rev_in_r,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_drum_hit(
    pitch: u8,
    start_idx: usize,
    max_len: usize,
    sr_f: f64,
    gain: f32,
    pan_l: f32,
    pan_r: f32,
    rev_send: f32,
    rng: &mut XorShift64,
    dry_l: &mut [f32],
    dry_r: &mut [f32],
    rev_in_l: &mut [f32],
    rev_in_r: &mut [f32],
) {
    match pitch {
        // Kick (35/36)
        35 | 36 => {
            let len = ((0.28 * sr_f) as usize).min(max_len);
            let mut phase = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let freq = 46.0 + 115.0 * (-t * 36.0).exp();
                phase += 2.0 * PI * freq / sr_f;
                let body = phase.sin() * (-t * 11.5).exp();
                let click = if t < 0.005 {
                    rng.next_f64() * (-t * 480.0).exp() * 0.35
                } else {
                    0.0
                };
                let sig = ((body + click) * 1.45).tanh() as f32 * gain * 0.72;
                let idx = start_idx + i;
                dry_l[idx] += sig * pan_l;
                dry_r[idx] += sig * pan_r;
                rev_in_l[idx] += sig * pan_l * (rev_send * 0.35);
                rev_in_r[idx] += sig * pan_r * (rev_send * 0.35);
            }
        }
        // Snare (38/40)
        38 | 40 => {
            let len = ((0.24 * sr_f) as usize).min(max_len);
            let mut phase = 0.0f64;
            let mut prev_n = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let f = 148.0 + 58.0 * (-t * 32.0).exp();
                phase += 2.0 * PI * f / sr_f;
                let shell = phase.sin() * (-t * 22.0).exp() * 0.52;
                let raw_n = rng.next_f64();
                let hp_n = raw_n - prev_n * 0.65;
                prev_n = raw_n;
                let wires = hp_n * (-t * 17.5).exp() * 0.65;
                let sig = ((shell + wires) * 1.25).tanh() as f32 * gain * 0.62;
                let idx = start_idx + i;
                dry_l[idx] += sig * pan_l;
                dry_r[idx] += sig * pan_r;
                rev_in_l[idx] += sig * pan_l * (rev_send * 1.4);
                rev_in_r[idx] += sig * pan_r * (rev_send * 1.4);
            }
        }
        // Clap (39)
        39 => {
            let len = ((0.22 * sr_f) as usize).min(max_len);
            let mut lp = 0.0f64;
            let mut prev = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let mut burst = 0.0f64;
                for &offset in &[0.0, 0.011, 0.022, 0.032] {
                    if t >= offset {
                        let dt = t - offset;
                        burst += (-dt * if offset > 0.03 { 20.0 } else { 110.0 }).exp();
                    }
                }
                let n = rng.next_f64();
                let hp = n - prev * 0.72;
                prev = n;
                lp = lp * 0.45 + hp * 0.55;
                let sig = (lp * burst * 0.65).tanh() as f32 * gain * 0.58;
                let idx = start_idx + i;
                dry_l[idx] += sig * pan_l;
                dry_r[idx] += sig * pan_r;
                rev_in_l[idx] += sig * pan_l * (rev_send * 1.6);
                rev_in_r[idx] += sig * pan_r * (rev_send * 1.6);
            }
        }
        // Closed / Pedal Hi-Hat (42/44) & Open Hi-Hat (46)
        42 | 44 | 46 => {
            let open = pitch == 46;
            let len = ((if open { 0.36 } else { 0.075 } * sr_f) as usize).min(max_len);
            let decay = if open { 9.5 } else { 52.0 };
            let metallic_freqs = [296.0, 418.0, 541.0, 683.0, 827.0, 1019.0];
            let mut prev_m = 0.0f64;
            let mut prev_m2 = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let mut metal = 0.0f64;
                for &mf in &metallic_freqs {
                    metal += if (2.0 * PI * mf * t).sin() >= 0.0 {
                        1.0
                    } else {
                        -1.0
                    };
                }
                metal = metal * 0.12 + rng.next_f64() * 0.62;
                // 二阶高通塑造清脆镲片高频
                let hp1 = metal - prev_m * 0.85;
                prev_m = metal;
                let hp2 = hp1 - prev_m2 * 0.82;
                prev_m2 = hp1;
                let env = (t / 0.001).min(1.0) * (-t * decay).exp();
                let sig = (hp2 * env) as f32 * gain * (if open { 0.36 } else { 0.32 });
                let idx = start_idx + i;
                dry_l[idx] += sig * pan_l;
                dry_r[idx] += sig * pan_r;
                rev_in_l[idx] += sig * pan_l * rev_send;
                rev_in_r[idx] += sig * pan_r * rev_send;
            }
        }
        // Crash / Ride Cymbal (49, 51, 55, 57)
        49 | 51 | 55 | 57 => {
            let is_ride = pitch == 51;
            let len = ((if is_ride { 0.55 } else { 0.82 } * sr_f) as usize).min(max_len);
            let decay = if is_ride { 5.8 } else { 3.6 };
            let freqs = [312.0, 467.0, 619.0, 811.0, 1187.0, 1733.0];
            let mut prev_l = 0.0f64;
            let mut prev_r = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let mut metal = 0.0f64;
                for &mf in &freqs {
                    metal += (2.0 * PI * mf * t).sin() * 0.14;
                }
                let nl = metal + rng.next_f64() * 0.55;
                let nr = metal + rng.next_f64() * 0.55;
                let hpl = nl - prev_l * 0.80;
                prev_l = nl;
                let hpr = nr - prev_r * 0.80;
                prev_r = nr;
                let bell = if is_ride {
                    (2.0 * PI * 3240.0 * t).sin() * (-t * 14.0).exp() * 0.22
                } else {
                    0.0
                };
                let env = (t / 0.003).min(1.0) * (-t * decay).exp();
                let out_l = ((hpl + bell) * env) as f32 * gain * 0.34 * pan_l;
                let out_r = ((hpr + bell) * env) as f32 * gain * 0.34 * pan_r;
                let idx = start_idx + i;
                dry_l[idx] += out_l;
                dry_r[idx] += out_r;
                rev_in_l[idx] += out_l * (rev_send * 1.8);
                rev_in_r[idx] += out_r * (rev_send * 1.8);
            }
        }
        // Toms (41, 43, 45, 47, 48, 50)
        41 | 43 | 45 | 47 | 48 | 50 => {
            let base_hz = match pitch {
                41 => 82.0,
                43 => 98.0,
                45 => 118.0,
                47 => 142.0,
                48 => 168.0,
                _ => 196.0,
            };
            let len = ((0.30 * sr_f) as usize).min(max_len);
            let mut phase = 0.0f64;
            for i in 0..len {
                let t = i as f64 / sr_f;
                let freq = base_hz + base_hz * 0.55 * (-t * 24.0).exp();
                phase += 2.0 * PI * freq / sr_f;
                let body = phase.sin() * (-t * 10.5).exp();
                let transient = if t < 0.008 {
                    rng.next_f64() * (-t * 280.0).exp() * 0.22
                } else {
                    0.0
                };
                let sig = ((body + transient) * 1.15).tanh() as f32 * gain * 0.56;
                let idx = start_idx + i;
                dry_l[idx] += sig * pan_l;
                dry_r[idx] += sig * pan_r;
                rev_in_l[idx] += sig * pan_l * rev_send;
                rev_in_r[idx] += sig * pan_r * rev_send;
            }
        }
        // Side Stick / Rimshot (37) 或其他打击乐回退
        _ => {
            let base_hz = if pitch == 37 {
                1480.0
            } else {
                (220.0 + (pitch as f64) * 12.0).min(2400.0)
            };
            let len = ((0.06 * sr_f) as usize).min(max_len);
            for i in 0..len {
                let t = i as f64 / sr_f;
                let sig = ((2.0 * PI * base_hz * t).sin() * 0.65
                    + (2.0 * PI * base_hz * 0.34 * t).sin() * 0.35
                    + rng.next_f64() * 0.18)
                    * (-t * 68.0).exp();
                let out = sig as f32 * gain * 0.45;
                let idx = start_idx + i;
                dry_l[idx] += out * pan_l;
                dry_r[idx] += out * pan_r;
                rev_in_l[idx] += out * pan_l * rev_send;
                rev_in_r[idx] += out * pan_r * rev_send;
            }
        }
    }
}

fn finalize_mix_to_wav(
    dry_l: &mut [f32],
    dry_r: &mut [f32],
    rev_in_l: &[f32],
    rev_in_r: &[f32],
    sr: u32,
) -> Vec<u8> {
    let n = dry_l.len();
    let mut reverb = StereoReverb::new();
    let mut dc_x_l = 0.0f32;
    let mut dc_y_l = 0.0f32;
    let mut dc_x_r = 0.0f32;
    let mut dc_y_r = 0.0f32;
    let dc_r = 0.9975f32;

    let fade_samples = ((sr as usize) / 200).min(n / 4).max(1); // 5ms 淡入淡出防爆音

    let data_bytes = n * 4; // 2ch * 2bytes(i16)
    let mut wav = Vec::with_capacity(44 + data_bytes);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&SYNTH_CHANNELS.to_le_bytes());
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&(sr * (SYNTH_CHANNELS as u32) * 2).to_le_bytes()); // byte_rate
    wav.extend_from_slice(&(SYNTH_CHANNELS * 2).to_le_bytes()); // block_align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits_per_sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_bytes as u32).to_le_bytes());

    for i in 0..n {
        let (wet_l, wet_r) = reverb.process_stereo(rev_in_l[i], rev_in_r[i]);
        let raw_l = dry_l[i] + wet_l * 0.42;
        let raw_r = dry_r[i] + wet_r * 0.42;

        // 1-pole DC blocker
        let bl = raw_l - dc_x_l + dc_r * dc_y_l;
        dc_x_l = raw_l;
        dc_y_l = bl;
        let br = raw_r - dc_x_r + dc_r * dc_y_r;
        dc_x_r = raw_r;
        dc_y_r = br;

        let mut env = 1.0f32;
        if i < fade_samples {
            env *= i as f32 / fade_samples as f32;
        }
        let rem = n - 1 - i;
        if rem < fade_samples {
            env *= rem as f32 / fade_samples as f32;
        }

        // tanh 软限幅防削波（严格保持在 (-0.96, 0.96) 以内）
        let out_l = (bl * 0.86 * env).tanh() * 0.95;
        let out_r = (br * 0.86 * env).tanh() * 0.95;

        let s_l = (out_l * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        let s_r = (out_r * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        wav.extend_from_slice(&s_l.to_le_bytes());
        wav.extend_from_slice(&s_r.to_le_bytes());
    }

    wav
}

// ============================================================================
// 纯 Rust 标准 SMF (.mid) 双向读写器
// ============================================================================

fn write_vlq(out: &mut Vec<u8>, mut value: u32) {
    let mut buf = [0u8; 4];
    let mut len = 1usize;
    buf[0] = (value & 0x7F) as u8;
    value >>= 7;
    while value > 0 && len < 4 {
        buf[len] = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
        len += 1;
    }
    for i in (0..len).rev() {
        out.push(buf[i]);
    }
}

fn read_vlq(data: &[u8], cursor: &mut usize) -> Result<u32, MidiServiceError> {
    let mut value = 0u32;
    for byte_idx in 0..4 {
        let Some(&b) = data.get(*cursor) else {
            return Err(MidiServiceError::InvalidRequest(
                "MIDI VLQ 变长编码提前截断".into(),
            ));
        };
        *cursor += 1;
        value = (value << 7) | ((b & 0x7F) as u32);
        if (b & 0x80) == 0 {
            return Ok(value);
        }
        if byte_idx == 3 {
            return Err(MidiServiceError::InvalidRequest(
                "MIDI VLQ 变长编码超过 4 字节规范上限".into(),
            ));
        }
    }
    unreachable!()
}

fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) -> Result<(), MidiServiceError> {
    let len = u32::try_from(payload.len())
        .map_err(|_| MidiServiceError::InvalidRequest("MIDI 轨道数据超过 4GB 规范上限".into()))?;
    out.extend_from_slice(tag);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

pub fn encode_project_smf(project: &MidiProject) -> Result<Vec<u8>, MidiServiceError> {
    let ppq = project.ppq.clamp(1, 0x7FFF);
    let bpm = if project.bpm.is_finite() {
        project.bpm.clamp(MIN_BPM, MAX_BPM)
    } else {
        default_bpm()
    };
    let ntrks = u16::try_from(1 + project.tracks.len())
        .map_err(|_| MidiServiceError::InvalidRequest("MIDI 轨道数量超出 SMF 规范上限".into()))?;

    let mut out = Vec::with_capacity(4096);
    // MThd (Format 1)
    let mut header = Vec::with_capacity(6);
    header.extend_from_slice(&1u16.to_be_bytes());
    header.extend_from_slice(&ntrks.to_be_bytes());
    header.extend_from_slice(&ppq.to_be_bytes());
    push_chunk(&mut out, b"MThd", &header)?;

    // Track 0: Tempo + Time Signature + Project Name Meta Track
    let mut meta_trk = Vec::new();
    let proj_name_bytes = project.name.as_bytes();
    let name_len = proj_name_bytes.len().min(255);
    write_vlq(&mut meta_trk, 0);
    meta_trk.extend_from_slice(&[0xFF, 0x03]);
    write_vlq(&mut meta_trk, name_len as u32);
    meta_trk.extend_from_slice(&proj_name_bytes[..name_len]);

    let us_per_quarter = (60_000_000.0 / (bpm as f64))
        .round()
        .clamp(1.0, 16_777_215.0) as u32;
    write_vlq(&mut meta_trk, 0);
    meta_trk.extend_from_slice(&[
        0xFF,
        0x51,
        0x03,
        ((us_per_quarter >> 16) & 0xFF) as u8,
        ((us_per_quarter >> 8) & 0xFF) as u8,
        (us_per_quarter & 0xFF) as u8,
    ]);

    let den_pow = match project.time_sig_den {
        1 => 0u8,
        2 => 1,
        4 => 2,
        8 => 3,
        16 => 4,
        32 => 5,
        _ => 2,
    };
    write_vlq(&mut meta_trk, 0);
    meta_trk.extend_from_slice(&[
        0xFF,
        0x58,
        0x04,
        project.time_sig_num.clamp(1, 32),
        den_pow,
        24,
        8,
    ]);

    // End of Track
    write_vlq(&mut meta_trk, 0);
    meta_trk.extend_from_slice(&[0xFF, 0x2F, 0x00]);
    push_chunk(&mut out, b"MTrk", &meta_trk)?;

    // Instrument tracks
    let mut next_melodic_ch = 0u8;
    for track in &project.tracks {
        let ch = if track.instrument == SynthInstrument::DrumKit {
            DRUM_CHANNEL
        } else if track.channel <= 15 && track.channel != DRUM_CHANNEL {
            track.channel
        } else {
            let assigned = next_melodic_ch;
            next_melodic_ch = (next_melodic_ch + 1) % 16;
            if next_melodic_ch == DRUM_CHANNEL {
                next_melodic_ch = 10;
            }
            assigned
        };

        let mut trk = Vec::new();
        // Track Name
        let tname = track.name.as_bytes();
        let tname_len = tname.len().min(255);
        write_vlq(&mut trk, 0);
        trk.extend_from_slice(&[0xFF, 0x03]);
        write_vlq(&mut trk, tname_len as u32);
        trk.extend_from_slice(&tname[..tname_len]);

        // Program Change
        write_vlq(&mut trk, 0);
        trk.push(0xC0 | ch);
        trk.push(track.instrument.gm_program() & 0x7F);

        // CC7 Volume & CC10 Pan
        let cc_vol = (track.volume.clamp(0.0, 1.0) * 127.0).round() as u8;
        write_vlq(&mut trk, 0);
        trk.extend_from_slice(&[0xB0 | ch, 7, cc_vol & 0x7F]);

        let cc_pan = (((track.pan.clamp(-1.0, 1.0) + 1.0) * 0.5) * 127.0).round() as u8;
        write_vlq(&mut trk, 0);
        trk.extend_from_slice(&[0xB0 | ch, 10, cc_pan & 0x7F]);

        // 构造排序事件：同一 tick 上 NoteOff(0) 先于 NoteOn(1)，防止连续同音高被提前截断
        #[derive(Clone, Copy)]
        struct RawMidiEvent {
            tick: u64,
            order: u8, // 0 = NoteOff, 1 = NoteOn
            pitch: u8,
            velocity: u8,
        }
        let mut events = Vec::with_capacity(track.notes.len() * 2);
        for note in &track.notes {
            let p = note.pitch.min(127);
            let v = note.velocity.clamp(1, 127);
            let end_tick = note.start_tick.saturating_add(note.duration_tick.max(1));
            events.push(RawMidiEvent {
                tick: note.start_tick,
                order: 1,
                pitch: p,
                velocity: v,
            });
            events.push(RawMidiEvent {
                tick: end_tick,
                order: 0,
                pitch: p,
                velocity: 0,
            });
        }
        events.sort_by_key(|ev| (ev.tick, ev.order, ev.pitch));

        let mut prev_tick = 0u64;
        for ev in events {
            let delta = ev.tick.saturating_sub(prev_tick).min(0x0FFF_FFFF) as u32;
            prev_tick = ev.tick;
            write_vlq(&mut trk, delta);
            if ev.order == 1 {
                trk.push(0x90 | ch);
                trk.push(ev.pitch);
                trk.push(ev.velocity);
            } else {
                trk.push(0x80 | ch);
                trk.push(ev.pitch);
                trk.push(0);
            }
        }

        // End of Track
        write_vlq(&mut trk, 0);
        trk.extend_from_slice(&[0xFF, 0x2F, 0x00]);
        push_chunk(&mut out, b"MTrk", &trk)?;
    }

    Ok(out)
}

pub fn decode_smf_to_project(
    name: Option<String>,
    bytes: &[u8],
) -> Result<MidiProject, MidiServiceError> {
    if bytes.is_empty() {
        return Err(MidiServiceError::InvalidRequest("MIDI 文件为空".into()));
    }
    if bytes.len() > MAX_SMF_IMPORT_BYTES {
        return Err(MidiServiceError::InvalidRequest(format!(
            "MIDI 文件超过 {} MB 安全上限",
            MAX_SMF_IMPORT_BYTES / (1024 * 1024)
        )));
    }
    if bytes.len() < 14 || &bytes[0..4] != b"MThd" {
        return Err(MidiServiceError::InvalidRequest(
            "无效的 MIDI 文件头（缺少 MThd 标识）".into(),
        ));
    }

    let header_len = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if header_len < 6 {
        return Err(MidiServiceError::InvalidRequest(
            "无效的 MIDI 头部长度".into(),
        ));
    }
    let header_end = 8usize
        .checked_add(header_len)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| MidiServiceError::InvalidRequest("MIDI 文件头越界截断".into()))?;

    let format = u16::from_be_bytes([bytes[8], bytes[9]]);
    let declared_tracks = u16::from_be_bytes([bytes[10], bytes[11]]) as usize;
    let division = u16::from_be_bytes([bytes[12], bytes[13]]);

    if format != 0 && format != 1 {
        return Err(MidiServiceError::InvalidRequest(format!(
            "暂不支持 SMF Format {format}（仅支持 Format 0 / Format 1）"
        )));
    }
    if declared_tracks == 0 || declared_tracks > 256 {
        return Err(MidiServiceError::InvalidRequest(format!(
            "无效的 MIDI 轨道数: {declared_tracks}"
        )));
    }
    if (division & 0x8000) != 0 || division == 0 {
        return Err(MidiServiceError::InvalidRequest(
            "暂不支持 SMPTE 时间码或 0 PPQ 的 MIDI 文件".into(),
        ));
    }
    let ppq = division;

    let mut pos = header_end;
    let mut parsed_tracks = 0usize;
    let mut first_bpm: Option<f32> = None;
    let mut first_time_sig: Option<(u8, u8)> = None;
    let mut meta_project_name: Option<String> = None;
    let mut imported_tracks: Vec<MidiTrack> = Vec::new();
    let mut total_notes_count = 0usize;

    while pos < bytes.len() && parsed_tracks < declared_tracks {
        if pos + 8 > bytes.len() {
            return Err(MidiServiceError::InvalidRequest(
                "MIDI Chunk 头部截断".into(),
            ));
        }
        let tag = &bytes[pos..pos + 4];
        let chunk_len = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let chunk_end = pos
            .checked_add(chunk_len)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| MidiServiceError::InvalidRequest("MIDI Chunk 载荷越界截断".into()))?;
        let chunk_data = &bytes[pos..chunk_end];
        pos = chunk_end;

        if tag != b"MTrk" {
            // 规范允许忽略未知第三方扩展 Chunk
            continue;
        }
        parsed_tracks += 1;

        let parsed = parse_mtrk(
            chunk_data,
            ppq,
            &mut first_bpm,
            &mut first_time_sig,
            &mut total_notes_count,
        )?;

        if parsed_tracks == 1 && parsed.notes_by_channel.is_empty() {
            if let Some(tname) = parsed.track_name {
                if !tname.trim().is_empty() {
                    meta_project_name = Some(tname.trim().to_owned());
                }
            }
            continue;
        }

        let multi_channel = parsed.notes_by_channel.len() > 1;
        for (ch, mut notes) in parsed.notes_by_channel {
            if notes.is_empty() {
                continue;
            }
            if imported_tracks.len() >= MAX_TRACKS {
                return Err(MidiServiceError::InvalidRequest(format!(
                    "导入 MIDI 轨道数超过 {MAX_TRACKS} 上限"
                )));
            }
            notes.sort_by_key(|n| (n.start_tick, n.pitch, n.duration_tick));
            let program = parsed.program_by_channel.get(&ch).copied().unwrap_or(0);
            let instrument = SynthInstrument::from_gm_program(program, ch);
            let vol = parsed
                .volume_by_channel
                .get(&ch)
                .copied()
                .unwrap_or(default_track_vol());
            let pan = parsed.pan_by_channel.get(&ch).copied().unwrap_or(0.0);
            let track_idx = imported_tracks.len();
            let track_name = match &parsed.track_name {
                Some(tname) if !tname.trim().is_empty() && !multi_channel => {
                    tname.trim().chars().take(MAX_TRACK_NAME_CHARS).collect()
                }
                Some(tname) if !tname.trim().is_empty() => format!(
                    "{} (Ch{})",
                    tname.trim().chars().take(48).collect::<String>(),
                    ch + 1
                ),
                _ => format!("{} {}", instrument.display_name(), track_idx + 1),
            };
            imported_tracks.push(MidiTrack {
                id: Uuid::new_v4().to_string(),
                name: track_name,
                instrument,
                channel: if instrument == SynthInstrument::DrumKit {
                    DRUM_CHANNEL
                } else {
                    ch
                },
                volume: vol.clamp(0.0, 1.5),
                pan: pan.clamp(-1.0, 1.0),
                muted: false,
                solo: false,
                color_hex: TRACK_COLOR_PALETTE[track_idx % TRACK_COLOR_PALETTE.len()].to_owned(),
                notes,
            });
        }
    }

    if parsed_tracks == 0 {
        return Err(MidiServiceError::InvalidRequest(
            "MIDI 文件中未找到任何有效的 MTrk 轨道".into(),
        ));
    }

    if imported_tracks.is_empty() {
        imported_tracks.push(MidiTrack {
            id: Uuid::new_v4().to_string(),
            name: SynthInstrument::MoonlightPiano.display_name().to_owned(),
            instrument: SynthInstrument::MoonlightPiano,
            channel: 0,
            volume: default_track_vol(),
            pan: 0.0,
            muted: false,
            solo: false,
            color_hex: default_track_color(),
            notes: Vec::new(),
        });
    }

    let project_name = match name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => validate_project_name(custom)?,
        None => meta_project_name
            .map(|s| s.chars().take(MAX_PROJECT_NAME_CHARS).collect())
            .unwrap_or_else(|| "导入的 MIDI 工程".to_owned()),
    };

    let bpm = first_bpm.unwrap_or(120.0).clamp(MIN_BPM, MAX_BPM);
    let (time_sig_num, time_sig_den) = first_time_sig.unwrap_or((4, 4));
    let bar_ticks = ticks_per_bar(ppq, time_sig_num, time_sig_den);
    let max_end_tick = imported_tracks
        .iter()
        .flat_map(|t| t.notes.iter())
        .map(|n| n.start_tick.saturating_add(n.duration_tick))
        .max()
        .unwrap_or(bar_ticks * DEFAULT_MIN_BARS);

    let now = Utc::now().to_rfc3339();
    let mut project = MidiProject {
        id: Uuid::new_v4().to_string(),
        name: project_name,
        bpm,
        time_sig_num,
        time_sig_den,
        ppq,
        scale_root: 0,
        scale_kind: default_scale_kind(),
        loop_enabled: true,
        loop_start_tick: 0,
        loop_end_tick: max_end_tick.max(bar_ticks),
        tracks: imported_tracks,
        duration_ms: 0,
        beat_markers_ms: Vec::new(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
        created_at: now.clone(),
        updated_at: now,
    };
    recompute_project_timing(&mut project);
    Ok(project)
}

struct ParsedMtrk {
    track_name: Option<String>,
    notes_by_channel: BTreeMap<u8, Vec<MidiNote>>,
    program_by_channel: HashMap<u8, u8>,
    volume_by_channel: HashMap<u8, f32>,
    pan_by_channel: HashMap<u8, f32>,
}

fn parse_mtrk(
    data: &[u8],
    ppq: u16,
    first_bpm: &mut Option<f32>,
    first_time_sig: &mut Option<(u8, u8)>,
    total_notes_count: &mut usize,
) -> Result<ParsedMtrk, MidiServiceError> {
    let mut cursor = 0usize;
    let mut abs_tick = 0u64;
    let mut running_status: Option<u8> = None;

    let mut track_name: Option<String> = None;
    let mut active_notes: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();
    let mut notes_by_channel: BTreeMap<u8, Vec<MidiNote>> = BTreeMap::new();
    let mut program_by_channel: HashMap<u8, u8> = HashMap::new();
    let mut volume_by_channel: HashMap<u8, f32> = HashMap::new();
    let mut pan_by_channel: HashMap<u8, f32> = HashMap::new();

    while cursor < data.len() {
        let delta = read_vlq(data, &mut cursor)? as u64;
        abs_tick = abs_tick.saturating_add(delta);

        let Some(&peek) = data.get(cursor) else {
            return Err(MidiServiceError::InvalidRequest(
                "MIDI 事件在状态字节处提前截断".into(),
            ));
        };

        let status = if (peek & 0x80) != 0 {
            cursor += 1;
            if peek < 0xF0 {
                running_status = Some(peek);
            } else {
                running_status = None;
            }
            peek
        } else {
            running_status.ok_or_else(|| {
                MidiServiceError::InvalidRequest("MIDI 流缺少状态字节且无 Running Status".into())
            })?
        };

        if status == 0xFF {
            let Some(&meta_type) = data.get(cursor) else {
                return Err(MidiServiceError::InvalidRequest("MIDI Meta 类型截断".into()));
            };
            cursor += 1;
            let meta_len = read_vlq(data, &mut cursor)? as usize;
            let meta_end = cursor
                .checked_add(meta_len)
                .filter(|&end| end <= data.len())
                .ok_or_else(|| MidiServiceError::InvalidRequest("MIDI Meta 载荷越界截断".into()))?;
            let payload = &data[cursor..meta_end];
            cursor = meta_end;

            match meta_type {
                0x2F => break, // End of Track
                0x03 => {
                    if track_name.is_none() {
                        let s = String::from_utf8_lossy(payload).trim().to_owned();
                        if !s.is_empty() {
                            track_name = Some(s);
                        }
                    }
                }
                0x51 if payload.len() == 3 => {
                    let us = ((payload[0] as u32) << 16)
                        | ((payload[1] as u32) << 8)
                        | (payload[2] as u32);
                    if us > 0 && first_bpm.is_none() {
                        let bpm = (60_000_000.0 / (us as f64)) as f32;
                        *first_bpm = Some(bpm.clamp(MIN_BPM, MAX_BPM));
                    }
                }
                0x58 if payload.len() >= 2 => {
                    if first_time_sig.is_none() {
                        let num = payload[0].clamp(1, 32);
                        let den = 1u8.checked_shl(payload[1] as u32).unwrap_or(4);
                        if matches!(den, 1 | 2 | 4 | 8 | 16 | 32) {
                            *first_time_sig = Some((num, den));
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        if status == 0xF0 || status == 0xF7 {
            let sysex_len = read_vlq(data, &mut cursor)? as usize;
            cursor = cursor
                .checked_add(sysex_len)
                .filter(|&end| end <= data.len())
                .ok_or_else(|| MidiServiceError::InvalidRequest("MIDI SysEx 载荷越界截断".into()))?;
            continue;
        }

        let event_type = status & 0xF0;
        let ch = status & 0x0F;
        match event_type {
            0x80 | 0x90 => {
                if cursor + 2 > data.len() {
                    return Err(MidiServiceError::InvalidRequest("MIDI 音符事件数据截断".into()));
                }
                let pitch = data[cursor] & 0x7F;
                let velocity = data[cursor + 1] & 0x7F;
                cursor += 2;

                if event_type == 0x90 && velocity > 0 {
                    active_notes
                        .entry((ch, pitch))
                        .or_default()
                        .push_back((abs_tick, velocity));
                } else if let Some(queue) = active_notes.get_mut(&(ch, pitch)) {
                    if let Some((start_tick, start_vel)) = queue.pop_front() {
                        push_imported_note(
                            &mut notes_by_channel,
                            total_notes_count,
                            ch,
                            pitch,
                            start_tick,
                            abs_tick.saturating_sub(start_tick).max(1),
                            start_vel,
                        )?;
                    }
                }
            }
            0xA0 | 0xE0 => {
                if cursor + 2 > data.len() {
                    return Err(MidiServiceError::InvalidRequest("MIDI 双字节事件截断".into()));
                }
                cursor += 2;
            }
            0xB0 => {
                if cursor + 2 > data.len() {
                    return Err(MidiServiceError::InvalidRequest("MIDI CC 事件截断".into()));
                }
                let cc = data[cursor] & 0x7F;
                let val = data[cursor + 1] & 0x7F;
                cursor += 2;
                if cc == 7 {
                    volume_by_channel
                        .entry(ch)
                        .or_insert_with(|| (val as f32) / 127.0);
                } else if cc == 10 {
                    pan_by_channel
                        .entry(ch)
                        .or_insert_with(|| ((val as f32) / 127.0) * 2.0 - 1.0);
                }
            }
            0xC0 => {
                if cursor + 1 > data.len() {
                    return Err(MidiServiceError::InvalidRequest(
                        "MIDI Program Change 截断".into(),
                    ));
                }
                let program = data[cursor] & 0x7F;
                cursor += 1;
                program_by_channel.entry(ch).or_insert(program);
            }
            0xD0 => {
                if cursor + 1 > data.len() {
                    return Err(MidiServiceError::InvalidRequest(
                        "MIDI Channel Pressure 截断".into(),
                    ));
                }
                cursor += 1;
            }
            _ => {
                return Err(MidiServiceError::InvalidRequest(format!(
                    "未知或非法的 MIDI 状态字节: 0x{status:02X}"
                )));
            }
        }
    }

    // 闭合未收到 NoteOff 的悬挂音符，避免丢音
    let fallback_end = abs_tick.max(ppq as u64);
    for ((ch, pitch), mut queue) in active_notes {
        while let Some((start_tick, start_vel)) = queue.pop_front() {
            let dur = fallback_end
                .saturating_sub(start_tick)
                .max((ppq / 2).max(1) as u64);
            push_imported_note(
                &mut notes_by_channel,
                total_notes_count,
                ch,
                pitch,
                start_tick,
                dur,
                start_vel,
            )?;
        }
    }

    Ok(ParsedMtrk {
        track_name,
        notes_by_channel,
        program_by_channel,
        volume_by_channel,
        pan_by_channel,
    })
}

fn push_imported_note(
    notes_by_channel: &mut BTreeMap<u8, Vec<MidiNote>>,
    total_notes_count: &mut usize,
    ch: u8,
    pitch: u8,
    start_tick: u64,
    duration_tick: u64,
    velocity: u8,
) -> Result<(), MidiServiceError> {
    if *total_notes_count >= MAX_TOTAL_NOTES {
        return Err(MidiServiceError::InvalidRequest(format!(
            "导入 MIDI 总音符数超过 {MAX_TOTAL_NOTES} 安全上限"
        )));
    }
    let entry = notes_by_channel.entry(ch).or_default();
    if entry.len() >= MAX_NOTES_PER_TRACK {
        return Err(MidiServiceError::InvalidRequest(format!(
            "导入 MIDI 单轨音符数超过 {MAX_NOTES_PER_TRACK} 安全上限"
        )));
    }
    entry.push(MidiNote {
        id: Uuid::new_v4().to_string(),
        pitch: pitch.min(127),
        start_tick,
        duration_tick: duration_tick.max(1),
        velocity: velocity.clamp(1, 127),
    });
    *total_notes_count += 1;
    Ok(())
}

// ============================================================================
// 单元测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_service() -> (MidiService, PathBuf) {
        let dir = std::env::temp_dir().join(format!("studio-midi-test-{}", Uuid::new_v4()));
        let svc = MidiService::open_at(dir.clone()).expect("open MidiService");
        (svc, dir)
    }

    fn cleanup(dir: PathBuf) {
        let _ = fs::remove_dir_all(dir);
    }

    fn inspect_wav_pcm(wav: &[u8]) -> (u32, u16, f32, f32, usize) {
        assert!(wav.len() > 44, "WAV 长度不足 44 字节");
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        let audio_fmt = u16::from_le_bytes([wav[20], wav[21]]);
        assert_eq!(audio_fmt, 1, "必须为 PCM 格式");
        let channels = u16::from_le_bytes([wav[22], wav[23]]);
        let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        let bits = u16::from_le_bytes([wav[34], wav[35]]);
        assert_eq!(bits, 16);
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
        assert_eq!(data_len, wav.len() - 44);
        assert_eq!(data_len % 4, 0);

        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut clipped = 0usize;
        let sample_count = data_len / 2;
        for chunk in wav[44..].chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
            if s == i16::MAX || s == i16::MIN {
                clipped += 1;
            }
            let f = (s as f32) / 32767.0;
            peak = peak.max(f.abs());
            sum_sq += (f as f64) * (f as f64);
        }
        let rms = (sum_sq / (sample_count.max(1) as f64)).sqrt() as f32;
        (sample_rate, channels, peak, rms, clipped)
    }

    #[test]
    fn test_four_builtin_templates_creation_and_metadata() {
        let (svc, dir) = temp_service();
        let templates = svc.list_templates();
        assert_eq!(templates.len(), 4);

        let expected_ids = [
            "moonlight_nocturne",
            "starlight_waltz",
            "cyber_pulse",
            "dawn_overture",
        ];
        for tid in expected_ids {
            assert!(templates.iter().any(|t| t.id == tid));
            let created = svc
                .create_project(MidiProjectCreateRequest {
                    name: String::new(),
                    bpm: None,
                    template_id: Some(tid.to_owned()),
                })
                .expect("create from template");
            assert!(!created.tracks.is_empty());
            assert!(created.duration_ms > 5_000);
            assert!(!created.beat_markers_ms.is_empty());
            let total_notes: usize = created.tracks.iter().map(|t| t.notes.len()).sum();
            assert!(total_notes >= 24, "模板 {tid} 音符数过少: {total_notes}");
        }

        let listed = svc.list_projects().expect("list projects");
        assert_eq!(listed.len(), 4);
        cleanup(dir);
    }

    #[test]
    fn test_undo_redo_40_step_cap_and_error_messages() {
        let (svc, dir) = temp_service();
        let proj = svc
            .create_project(MidiProjectCreateRequest {
                name: "历史栈测试".into(),
                bpm: Some(100.0),
                template_id: None,
            })
            .expect("create");

        // 无撤回/恢复记录时返回明确错误
        let err = svc.undo_project(&proj.id).unwrap_err();
        assert!(err.to_string().contains("当前没有可撤回的编曲记录"));
        let err = svc.redo_project(&proj.id).unwrap_err();
        assert!(err.to_string().contains("当前没有可恢复的编曲记录"));

        // 连续做 45 次编辑（BPM 从 101..=145），栈深应封顶在 40
        for step in 1..=45u32 {
            let updated = svc
                .edit_project(
                    &proj.id,
                    MidiEdit::SetMeta {
                        name: None,
                        bpm: Some(100.0 + step as f32),
                        time_sig_num: None,
                        time_sig_den: None,
                        scale_root: None,
                        scale_kind: None,
                        loop_enabled: None,
                        loop_start_tick: None,
                        loop_end_tick: None,
                    },
                )
                .expect("edit bpm");
            assert_eq!(updated.undo_count, (step as usize).min(MAX_MIDI_UNDO_STEPS));
            assert_eq!(updated.redo_count, 0);
            assert!(updated.can_undo);
            assert!(!updated.can_redo);
        }

        // 连续撤回 40 次：最终停在 BPM=105（因为前 5 步已从 40 步队列头部淘汰）
        let mut last = svc.get_project(&proj.id).expect("get");
        assert_eq!(last.bpm, 145.0);
        for i in 1..=40 {
            last = svc.undo_project(&proj.id).expect("undo");
            assert_eq!(last.bpm, 145.0 - i as f32);
            assert_eq!(last.redo_count, i);
        }
        assert_eq!(last.bpm, 105.0);
        assert!(!last.can_undo);
        assert!(last.can_redo);
        assert!(svc.undo_project(&proj.id).is_err());

        // 恢复 10 次并再做一次新编辑：redo 栈必须清空
        for _ in 0..10 {
            last = svc.redo_project(&proj.id).expect("redo");
        }
        assert_eq!(last.bpm, 115.0);
        assert_eq!(last.redo_count, 30);

        let branched = svc
            .edit_project(
                &proj.id,
                MidiEdit::SetMeta {
                    name: Some("分支编辑".into()),
                    bpm: None,
                    time_sig_num: None,
                    time_sig_den: None,
                    scale_root: None,
                    scale_kind: None,
                    loop_enabled: None,
                    loop_start_tick: None,
                    loop_end_tick: None,
                },
            )
            .expect("branch edit");
        assert_eq!(branched.redo_count, 0);
        assert!(!branched.can_redo);
        cleanup(dir);
    }

    #[test]
    fn test_all_midi_edit_operations_and_persistence() {
        let (svc, dir) = temp_service();
        let proj = svc
            .create_project(MidiProjectCreateRequest {
                name: "全操作工程".into(),
                bpm: Some(120.0),
                template_id: None,
            })
            .expect("create");
        let first_track_id = proj.tracks[0].id.clone();

        // 1. SetMeta
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::SetMeta {
                    name: Some("改名工程".into()),
                    bpm: Some(124.0),
                    time_sig_num: Some(3),
                    time_sig_den: Some(4),
                    scale_root: Some(7),
                    scale_kind: Some("lydian".into()),
                    loop_enabled: Some(true),
                    loop_start_tick: Some(0),
                    loop_end_tick: Some(5760),
                },
            )
            .expect("set_meta");
        assert_eq!(p.name, "改名工程");
        assert_eq!(p.bpm, 124.0);
        assert_eq!(p.time_sig_num, 3);
        assert_eq!(p.scale_root, 7);
        assert_eq!(p.scale_kind, "lydian");

        // 2. AddTrack
        let drum_track_id = "track-drum-1".to_owned();
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::AddTrack {
                    track: MidiTrack {
                        id: drum_track_id.clone(),
                        name: "鼓轨".into(),
                        instrument: SynthInstrument::DrumKit,
                        channel: 0, // 应自动纠正为 9
                        volume: 0.9,
                        pan: 0.0,
                        muted: false,
                        solo: false,
                        color_hex: "#ff0055".into(),
                        notes: vec![],
                    },
                },
            )
            .expect("add_track");
        assert_eq!(p.tracks.len(), 2);
        assert_eq!(p.tracks[1].channel, DRUM_CHANNEL);

        // 3. UpdateTrack
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::UpdateTrack {
                    track_id: first_track_id.clone(),
                    name: Some("主旋律竖琴".into()),
                    instrument: Some(SynthInstrument::PluckHarp),
                    volume: Some(0.95),
                    pan: Some(-0.35),
                    muted: Some(false),
                    solo: Some(true),
                    color_hex: Some("#00ffaa".into()),
                },
            )
            .expect("update_track");
        assert_eq!(p.tracks[0].instrument, SynthInstrument::PluckHarp);
        assert_eq!(p.tracks[0].pan, -0.35);
        assert!(p.tracks[0].solo);

        // 4. AddNotes
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::AddNotes {
                    track_id: first_track_id.clone(),
                    notes: vec![
                        MidiNote {
                            id: "n1".into(),
                            pitch: 60,
                            start_tick: 0,
                            duration_tick: 480,
                            velocity: 96,
                        },
                        MidiNote {
                            id: "n2".into(),
                            pitch: 64,
                            start_tick: 480,
                            duration_tick: 480,
                            velocity: 100,
                        },
                    ],
                },
            )
            .expect("add_notes");
        assert_eq!(p.tracks[0].notes.len(), 2);

        // 5. UpdateNote
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::UpdateNote {
                    track_id: first_track_id.clone(),
                    note: MidiNote {
                        id: "n1".into(),
                        pitch: 67,
                        start_tick: 240,
                        duration_tick: 720,
                        velocity: 110,
                    },
                },
            )
            .expect("update_note");
        assert_eq!(
            p.tracks[0]
                .notes
                .iter()
                .find(|n| n.id == "n1")
                .unwrap()
                .pitch,
            67
        );

        // 6. RemoveNotes
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::RemoveNotes {
                    track_id: first_track_id.clone(),
                    note_ids: vec!["n2".into()],
                },
            )
            .expect("remove_notes");
        assert_eq!(p.tracks[0].notes.len(), 1);

        // 7. ClearTrack
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::ClearTrack {
                    track_id: first_track_id.clone(),
                },
            )
            .expect("clear_track");
        assert!(p.tracks[0].notes.is_empty());

        // 8. RemoveTrack
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::RemoveTrack {
                    track_id: drum_track_id,
                },
            )
            .expect("remove_track");
        assert_eq!(p.tracks.len(), 1);

        // 9. ReplaceTracks
        let p = svc
            .edit_project(
                &proj.id,
                MidiEdit::ReplaceTracks {
                    tracks: vec![MidiTrack {
                        id: "replaced-1".into(),
                        name: "弦乐替换".into(),
                        instrument: SynthInstrument::StringEnsemble,
                        channel: 0,
                        volume: 0.8,
                        pan: 0.1,
                        muted: false,
                        solo: false,
                        color_hex: "#38bdf8".into(),
                        notes: vec![mk_note(60, 0, 960, 90)],
                    }],
                },
            )
            .expect("replace_tracks");
        assert_eq!(p.tracks.len(), 1);
        assert_eq!(p.tracks[0].id, "replaced-1");

        // 重开实例验证 SQLite 持久化
        drop(svc);
        let svc2 = MidiService::open_at(dir.clone()).expect("reopen");
        let loaded = svc2.get_project(&proj.id).expect("reload");
        assert_eq!(loaded.name, "改名工程");
        assert_eq!(loaded.tracks[0].id, "replaced-1");
        assert!(svc2.delete_project(&proj.id).expect("delete"));
        assert!(!svc2.delete_project(&proj.id).expect("delete twice"));
        cleanup(dir);
    }

    #[test]
    fn test_all_eight_instruments_render_valid_non_silent_unclipped_wav() {
        for instrument in SynthInstrument::ALL {
            let notes = if instrument == SynthInstrument::DrumKit {
                vec![
                    mk_note(36, 0, 240, 112),
                    mk_note(38, 480, 240, 108),
                    mk_note(42, 240, 120, 90),
                    mk_note(46, 720, 240, 92),
                    mk_note(39, 960, 240, 96),
                    mk_note(49, 0, 480, 90),
                    mk_note(47, 1200, 240, 100),
                ]
            } else {
                vec![
                    mk_note(60, 0, 480, 110),
                    mk_note(64, 0, 480, 106),
                    mk_note(67, 0, 480, 108),
                    mk_note(72, 480, 480, 115),
                ]
            };

            let rendered = render_notes_preview_wav(instrument, &notes, 120.0, DEFAULT_PPQ);
            let (sr, ch, peak, rms, clipped) = inspect_wav_pcm(&rendered.wav_bytes);
            assert_eq!(sr, SYNTH_SAMPLE_RATE);
            assert_eq!(ch, SYNTH_CHANNELS);
            assert!(
                peak > 0.05 && peak < 0.99,
                "音色 {:?} 峰值异常: peak={peak}",
                instrument
            );
            assert!(
                rms > 0.005,
                "音色 {:?} RMS 过小接近静音: rms={rms}",
                instrument
            );
            assert_eq!(clipped, 0, "音色 {:?} 发生硬削波 clipped={clipped}", instrument);
        }
    }

    #[test]
    fn test_extreme_dense_chord_soft_clipper_prevents_hard_clipping() {
        // 24 个满力度重叠音符同时触发，校验 tanh 软限幅确保零硬削波
        let mut notes = Vec::new();
        for p in 48..72u8 {
            notes.push(mk_note(p, 0, 960, 127));
        }
        let rendered =
            render_notes_preview_wav(SynthInstrument::MoonlightPiano, &notes, 120.0, DEFAULT_PPQ);
        let (_, _, peak, rms, clipped) = inspect_wav_pcm(&rendered.wav_bytes);
        assert!(peak > 0.7 && peak <= 0.96, "软限幅峰值应在 (0.7, 0.96]，实际 {peak}");
        assert!(rms > 0.1);
        assert_eq!(clipped, 0, "密集满力度和弦不应发生硬削波");
    }

    #[test]
    fn test_solo_and_mute_mixing_logic() {
        let base_notes = vec![mk_note(60, 0, 480, 110)];
        let now = Utc::now().to_rfc3339();
        let make_proj = |muted_a: bool, solo_a: bool, muted_b: bool, solo_b: bool| MidiProject {
            id: "mix-test".into(),
            name: "混音测试".into(),
            bpm: 120.0,
            time_sig_num: 4,
            time_sig_den: 4,
            ppq: DEFAULT_PPQ,
            scale_root: 0,
            scale_kind: "major".into(),
            loop_enabled: false,
            loop_start_tick: 0,
            loop_end_tick: 0,
            tracks: vec![
                MidiTrack {
                    id: "a".into(),
                    name: "左声道钢琴".into(),
                    instrument: SynthInstrument::MoonlightPiano,
                    channel: 0,
                    volume: 1.0,
                    pan: -1.0, // 全左
                    muted: muted_a,
                    solo: solo_a,
                    color_hex: "#fff".into(),
                    notes: base_notes.clone(),
                },
                MidiTrack {
                    id: "b".into(),
                    name: "右声道贝斯".into(),
                    instrument: SynthInstrument::SynthBass,
                    channel: 1,
                    volume: 1.0,
                    pan: 1.0, // 全右
                    muted: muted_b,
                    solo: solo_b,
                    color_hex: "#000".into(),
                    notes: base_notes.clone(),
                },
            ],
            duration_ms: 0,
            beat_markers_ms: vec![],
            can_undo: false,
            can_redo: false,
            undo_count: 0,
            redo_count: 0,
            created_at: now.clone(),
            updated_at: now.clone(),
        };

        // 全部静音 -> 完全静音
        let all_muted = render_project_to_wav(&make_proj(true, false, true, false));
        let (_, _, peak_muted, _, _) = inspect_wav_pcm(&all_muted.wav_bytes);
        assert!(peak_muted < 0.0001, "全部 Mute 时应静音，实际 peak={peak_muted}");

        // 仅 B 轨 Solo（A 未静音，但因 B solo 而被屏蔽；B 全右 pan=+1.0）
        let solo_b = render_project_to_wav(&make_proj(false, false, false, true));
        let mut energy_l = 0.0f64;
        let mut energy_r = 0.0f64;
        for frame in solo_b.wav_bytes[44..].chunks_exact(4) {
            let l = i16::from_le_bytes([frame[0], frame[1]]) as f64;
            let r = i16::from_le_bytes([frame[2], frame[3]]) as f64;
            energy_l += l * l;
            energy_r += r * r;
        }
        assert!(energy_r > 1e6, "Solo 右声道轨必须有足够能量");
        // SynthBass 仅 6% 混响发送到对侧，右声道能量应远大于左声道
        assert!(
            energy_r > energy_l * 25.0,
            "Solo B(pan=+1) 时右声道应压倒左声道: L={energy_l}, R={energy_r}"
        );
    }

    #[test]
    fn test_smf_export_and_import_roundtrip_fidelity() {
        let (svc, dir) = temp_service();
        let orig = svc
            .create_project(MidiProjectCreateRequest {
                name: "星环往返测试".into(),
                bpm: None,
                template_id: Some("starlight_waltz".into()),
            })
            .expect("create template");

        let smf_bytes = svc.export_smf(&orig.id).expect("export smf");
        assert_eq!(&smf_bytes[0..4], b"MThd");

        let imported = svc
            .import_smf(Some("往返导入版".into()), &smf_bytes)
            .expect("import smf");

        assert_eq!(imported.name, "往返导入版");
        assert!((imported.bpm - orig.bpm).abs() < 0.05);
        assert_eq!(imported.time_sig_num, orig.time_sig_num);
        assert_eq!(imported.time_sig_den, orig.time_sig_den);
        assert_eq!(imported.ppq, orig.ppq);
        assert_eq!(imported.tracks.len(), orig.tracks.len());

        for (t_orig, t_imp) in orig.tracks.iter().zip(imported.tracks.iter()) {
            assert_eq!(t_imp.instrument, t_orig.instrument);
            assert_eq!(t_imp.channel, t_orig.channel);
            assert_eq!(t_imp.notes.len(), t_orig.notes.len());
            for (n_orig, n_imp) in t_orig.notes.iter().zip(t_imp.notes.iter()) {
                assert_eq!(n_imp.pitch, n_orig.pitch);
                assert_eq!(n_imp.start_tick, n_orig.start_tick);
                assert_eq!(n_imp.duration_tick, n_orig.duration_tick);
                assert_eq!(n_imp.velocity, n_orig.velocity);
            }
        }
        cleanup(dir);
    }

    #[test]
    fn test_smf_import_format0_running_status_and_vel0_note_off() {
        let (svc, dir) = temp_service();
        // 手工构造 Format 0 .mid：含 Tempo Meta + Running Status + velocity=0 NoteOff + Ch0 & Ch9
        let mut trk = Vec::new();
        // Delta 0: Tempo 120 BPM (500_000 us = 0x07A120)
        trk.extend_from_slice(&[0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20]);
        // Delta 0: Ch0 NoteOn C4 vel=100
        trk.extend_from_slice(&[0x00, 0x90, 60, 100]);
        // Delta 480 (VLQ 0x83 0x60): Running Status NoteOn C4 vel=0 (等价 NoteOff)
        trk.extend_from_slice(&[0x83, 0x60, 60, 0]);
        // Delta 0: Running Status NoteOn E4 vel=92
        trk.extend_from_slice(&[0x00, 64, 92]);
        // Delta 480: Running Status NoteOn E4 vel=0
        trk.extend_from_slice(&[0x83, 0x60, 64, 0]);
        // Delta 0: Ch9 Kick NoteOn 36 vel=110
        trk.extend_from_slice(&[0x00, 0x99, 36, 110]);
        // Delta 240 (VLQ 0x81 0x70): Ch9 NoteOn 36 vel=0
        trk.extend_from_slice(&[0x81, 0x70, 36, 0]);
        // End of Track
        trk.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);

        let mut mid = Vec::new();
        mid.extend_from_slice(b"MThd");
        mid.extend_from_slice(&6u32.to_be_bytes());
        mid.extend_from_slice(&0u16.to_be_bytes()); // Format 0
        mid.extend_from_slice(&1u16.to_be_bytes()); // 1 track
        mid.extend_from_slice(&480u16.to_be_bytes()); // 480 PPQ
        mid.extend_from_slice(b"MTrk");
        mid.extend_from_slice(&(trk.len() as u32).to_be_bytes());
        mid.extend_from_slice(&trk);

        let proj = svc
            .import_smf(Some("Format0 RunningStatus".into()), &mid)
            .expect("import format 0");
        assert!((proj.bpm - 120.0).abs() < 0.05);
        assert_eq!(proj.tracks.len(), 2, "Format 0 多通道应拆分成独立轨");
        assert_eq!(proj.tracks[0].notes.len(), 2);
        assert_eq!(proj.tracks[0].notes[0].pitch, 60);
        assert_eq!(proj.tracks[0].notes[0].duration_tick, 480);
        assert_eq!(proj.tracks[0].notes[1].pitch, 64);
        assert_eq!(proj.tracks[0].notes[1].start_tick, 480);
        assert_eq!(proj.tracks[1].instrument, SynthInstrument::DrumKit);
        assert_eq!(proj.tracks[1].channel, DRUM_CHANNEL);
        assert_eq!(proj.tracks[1].notes[0].pitch, 36);
        assert_eq!(proj.tracks[1].notes[0].duration_tick, 240);
        cleanup(dir);
    }

    #[test]
    fn test_malicious_and_oversized_smf_rejected_safely() {
        let (svc, dir) = temp_service();

        // 1. 空字节
        assert!(svc.import_smf(None, &[]).is_err());

        // 2. 超过 4MB 上限
        let oversized = vec![0u8; MAX_SMF_IMPORT_BYTES + 1];
        let err = svc.import_smf(None, &oversized).unwrap_err();
        assert!(err.to_string().contains("4 MB"));

        // 3. 伪造魔数
        assert!(svc.import_smf(None, b"NOT_A_MIDI_FILE_123456").is_err());

        // 4. Chunk 长度声明溢出越界
        let mut truncated_chunk = Vec::new();
        truncated_chunk.extend_from_slice(b"MThd");
        truncated_chunk.extend_from_slice(&6u32.to_be_bytes());
        truncated_chunk.extend_from_slice(&1u16.to_be_bytes());
        truncated_chunk.extend_from_slice(&1u16.to_be_bytes());
        truncated_chunk.extend_from_slice(&480u16.to_be_bytes());
        truncated_chunk.extend_from_slice(b"MTrk");
        truncated_chunk.extend_from_slice(&999_999u32.to_be_bytes());
        truncated_chunk.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
        assert!(svc.import_smf(None, &truncated_chunk).is_err());

        // 5. 畸形超长 5 字节 VLQ
        let mut bad_vlq = Vec::new();
        bad_vlq.extend_from_slice(b"MThd");
        bad_vlq.extend_from_slice(&6u32.to_be_bytes());
        bad_vlq.extend_from_slice(&0u16.to_be_bytes());
        bad_vlq.extend_from_slice(&1u16.to_be_bytes());
        bad_vlq.extend_from_slice(&480u16.to_be_bytes());
        bad_vlq.extend_from_slice(b"MTrk");
        bad_vlq.extend_from_slice(&6u32.to_be_bytes());
        bad_vlq.extend_from_slice(&[0x81, 0x81, 0x81, 0x81, 0x00, 0x00]);
        assert!(svc.import_smf(None, &bad_vlq).is_err());

        // 6. SMPTE division (最高位为 1)
        let mut smpte = Vec::new();
        smpte.extend_from_slice(b"MThd");
        smpte.extend_from_slice(&6u32.to_be_bytes());
        smpte.extend_from_slice(&0u16.to_be_bytes());
        smpte.extend_from_slice(&1u16.to_be_bytes());
        smpte.extend_from_slice(&0xE728u16.to_be_bytes());
        assert!(svc.import_smf(None, &smpte).is_err());

        cleanup(dir);
    }

    #[test]
    fn test_serde_camel_case_and_missing_fields_defaults() {
        // 缺省字段反序列化兼容测试
        let note: MidiNote = serde_json::from_str(r#"{"pitch":64}"#).expect("note default");
        assert_eq!(note.pitch, 64);
        assert_eq!(note.start_tick, 0);
        assert_eq!(note.duration_tick, DEFAULT_PPQ as u64);
        assert_eq!(note.velocity, 96);

        let track: MidiTrack = serde_json::from_str(r#"{}"#).expect("track default");
        assert_eq!(track.instrument, SynthInstrument::MoonlightPiano);
        assert!((track.volume - 0.85).abs() < 0.001);
        assert!(!track.color_hex.is_empty());

        let project: MidiProject = serde_json::from_str(r#"{"name":"极简"}"#).expect("project default");
        assert_eq!(project.ppq, DEFAULT_PPQ);
        assert_eq!(project.scale_kind, "major");

        // MidiEdit tagged enum JSON 协议验证
        let edit_json = r#"{"operation":"add_notes","trackId":"trk-1","notes":[{"pitch":60,"startTick":0,"durationTick":480,"velocity":100}]}"#;
        let parsed: MidiEdit = serde_json::from_str(edit_json).expect("edit parse");
        match parsed {
            MidiEdit::AddNotes { track_id, notes } => {
                assert_eq!(track_id, "trk-1");
                assert_eq!(notes.len(), 1);
                assert_eq!(notes[0].pitch, 60);
            }
            _ => panic!("expected AddNotes"),
        }
    }

    #[test]
    fn test_save_project_and_beat_markers_precision() {
        let (svc, dir) = temp_service();
        let proj = svc
            .create_project(MidiProjectCreateRequest {
                name: "拍点精度测试".into(),
                bpm: Some(120.0),
                template_id: None,
            })
            .expect("create");
        // 120 BPM 4/4 默认 4 小节 = 8000ms，每拍 500ms => 16 个拍点 (0, 500, ..., 7500)
        assert_eq!(proj.duration_ms, 8000);
        assert_eq!(proj.beat_markers_ms.len(), 16);
        assert_eq!(proj.beat_markers_ms[0], 0);
        assert_eq!(proj.beat_markers_ms[1], 500);
        assert_eq!(proj.beat_markers_ms[15], 7500);

        // save_project 修改 BPM 为 100（每拍 600ms）并校验可撤回
        let saved = svc
            .save_project(
                &proj.id,
                MidiProjectUpdateRequest {
                    bpm: Some(100.0),
                    name: Some("已保存 100 BPM".into()),
                    ..Default::default()
                },
            )
            .expect("save");
        assert_eq!(saved.bpm, 100.0);
        assert_eq!(saved.duration_ms, 9600);
        assert_eq!(saved.beat_markers_ms[1], 600);
        assert!(saved.can_undo);
        assert_eq!(saved.undo_count, 1);

        let undone = svc.undo_project(&proj.id).expect("undo save");
        assert_eq!(undone.bpm, 120.0);
        assert_eq!(undone.name, "拍点精度测试");
        cleanup(dir);
    }

    #[test]
    fn test_service_render_wav_for_full_template() {
        let (svc, dir) = temp_service();
        let proj = svc
            .create_project(MidiProjectCreateRequest {
                name: "完整夜曲渲染".into(),
                bpm: None,
                template_id: Some("moonlight_nocturne".into()),
            })
            .expect("create");
        let audio = svc.render_wav(&proj.id).expect("render wav");
        assert_eq!(audio.sample_rate, SYNTH_SAMPLE_RATE);
        assert_eq!(audio.channels, SYNTH_CHANNELS);
        assert_eq!(audio.duration_ms, proj.duration_ms);
        assert_eq!(audio.beat_markers_ms, proj.beat_markers_ms);
        let (sr, ch, peak, rms, clipped) = inspect_wav_pcm(&audio.wav_bytes);
        assert_eq!(sr, 48_000);
        assert_eq!(ch, 2);
        assert!(peak > 0.2 && peak < 0.99);
        assert!(rms > 0.02);
        assert_eq!(clipped, 0);
        cleanup(dir);
    }

    #[test]
    fn test_validation_rejects_invalid_inputs_without_polluting_undo_stack() {
        let (svc, dir) = temp_service();
        let proj = svc
            .create_project(MidiProjectCreateRequest {
                name: "校验测试".into(),
                bpm: Some(120.0),
                template_id: None,
            })
            .expect("create");
        let track_id = proj.tracks[0].id.clone();

        // 非法 BPM
        assert!(
            svc.save_project(
                &proj.id,
                MidiProjectUpdateRequest {
                    bpm: Some(999.0),
                    ..Default::default()
                }
            )
            .is_err()
        );
        // 非法 pitch (>127)
        assert!(
            svc.edit_project(
                &proj.id,
                MidiEdit::AddNotes {
                    track_id: track_id.clone(),
                    notes: vec![MidiNote {
                        id: "bad".into(),
                        pitch: 128,
                        start_tick: 0,
                        duration_tick: 480,
                        velocity: 80,
                    }],
                }
            )
            .is_err()
        );
        // 非法 duration_tick = 0
        assert!(
            svc.edit_project(
                &proj.id,
                MidiEdit::AddNotes {
                    track_id: track_id.clone(),
                    notes: vec![MidiNote {
                        id: "bad-dur".into(),
                        pitch: 60,
                        start_tick: 0,
                        duration_tick: 0,
                        velocity: 80,
                    }],
                }
            )
            .is_err()
        );
        // 校验失败不得污染 undo 栈
        let after = svc.get_project(&proj.id).expect("get");
        assert_eq!(after.undo_count, 0);
        assert!(!after.can_undo);
        cleanup(dir);
    }
}
