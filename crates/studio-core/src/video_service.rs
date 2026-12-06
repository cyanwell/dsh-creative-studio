use super::gallery_service::{
    GalleryThumbnail, MAX_THUMBNAIL_BYTES, read_thumbnail_cache, write_thumbnail_cache,
};
use super::video_hw::{self, apply_no_window};
pub use super::video_hw::VideoHardwareInfo;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use image::GenericImageView;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use studio_api::{
    ApiError, ApiErrorCode, ArtifactRef, GalleryItem, JobReceipt, JobState, KenBurnsMotion,
    PipKeyframe, VideoAudioClip, VideoCanvasSpec, VideoEffect, VideoFilterPreset, VideoPipClip,
    VideoTextOverlay, VideoTransition, VideoTransitionKind,
};
use thiserror::Error;
use uuid::Uuid;

const MAX_CLIPS: usize = 256;
const MAX_OVERLAYS: usize = 128;
const MAX_AUDIO_CLIPS: usize = 32;
const MAX_PIP_CLIPS: usize = 32;
const MAX_PIP_KEYFRAMES: usize = 64;
const MAX_UNDO_STEPS: usize = 40;
const MAX_DURATION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const MAX_DIMENSION: u32 = 3840;
const OUTPUT_CAPTURE_LIMIT: usize = 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 512;
const MAX_VIDEO_THUMBNAIL_INPUT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PREVIEW_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_PREVIEW_STRIP_PIPE_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_STRIP_CLIP_TIMEOUT_MS: u64 = 45_000;
const PREVIEW_STRIP_CACHE_CAPACITY: usize = 4;
const DEFAULT_PREVIEW_STRIP_FPS: u32 = 12;
const DEFAULT_PREVIEW_STRIP_EDGE: u32 = 480;
const DEFAULT_PREVIEW_STRIP_MAX_FRAMES: usize = 180;
const VIDEO_THUMBNAIL_TIMEOUT_MS: u64 = 8000;
const VIDEO_THUMBNAIL_EDGE: u32 = 320;
const DEFAULT_IMAGE_CLIP_DURATION_MS: u64 = 4000;

/// Backward- and architecture-compatible error alias.
pub type VideoError = VideoServiceError;
/// Alias for media/asset registration records returned by import/register helpers.
pub type VideoAssetRecord = VideoMediaRef;

#[derive(Debug, Error)]
pub enum VideoServiceError {
    #[error("Video I/O operation failed")]
    Io(#[from] io::Error),
    #[error("Video SQLite operation failed")]
    Storage(#[from] rusqlite::Error),
    #[error("Video project JSON is invalid")]
    Json(#[from] serde_json::Error),
    #[error("Video service lock is poisoned")]
    Lock,
    #[error("Invalid video request: {0}")]
    InvalidRequest(String),
    #[error("Video project was not found")]
    ProjectNotFound,
    #[error("Video media was not found")]
    MediaNotFound,
    #[error("Video asset was not found")]
    AssetNotFound,
    #[error("Video export job was not found")]
    ExportJobNotFound,
    #[error("Video export request id was reused with different input")]
    IdempotencyConflict,
    #[error("FFmpeg or ffprobe is unavailable")]
    ToolUnavailable,
    #[error("FFmpeg/ffprobe command timed out")]
    ToolTimeout,
    #[error("FFmpeg/ffprobe failed: {0}")]
    ToolFailed(String),
    #[error("Selected media is not a readable video")]
    InvalidMedia,
    #[error("Video export produced no output")]
    EmptyOutput,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoConfig {
    pub ffmpeg_program: Option<PathBuf>,
    pub ffprobe_program: Option<PathBuf>,
    pub max_media_bytes: u64,
    pub command_timeout_ms: u64,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            ffmpeg_program: None,
            ffprobe_program: None,
            max_media_bytes: 50 * 1024 * 1024 * 1024,
            command_timeout_ms: 30 * 60 * 1000,
        }
    }
}

fn default_clip_kind() -> String {
    "video".to_owned()
}

fn default_one_f32() -> f32 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoProject {
    pub id: String,
    pub name: String,
    pub zoom: f32,
    pub clips: Vec<VideoClip>,
    #[serde(default)]
    pub pip_clips: Vec<VideoPipClip>,
    #[serde(default)]
    pub overlays: Vec<VideoTextOverlay>,
    #[serde(default)]
    pub audio_clips: Vec<VideoAudioClip>,
    #[serde(default)]
    pub canvas: VideoCanvasSpec,
    pub updated_at: String,
    #[serde(default, rename = "canUndo")]
    pub can_undo: bool,
    #[serde(default, rename = "canRedo")]
    pub can_redo: bool,
    #[serde(default, rename = "undoCount")]
    pub undo_count: usize,
    #[serde(default, rename = "redoCount")]
    pub redo_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoClip {
    pub id: String,
    pub media_id: String,
    pub name: String,
    pub source_duration_ms: u64,
    pub in_ms: u64,
    pub out_ms: u64,
    #[serde(default = "default_clip_kind")]
    pub kind: String,
    #[serde(default = "default_one_f32")]
    pub speed: f32,
    #[serde(default = "default_one_f32")]
    pub volume: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub effects: VideoEffect,
    #[serde(default)]
    pub transition_in: Option<VideoTransition>,
    #[serde(default)]
    pub ken_burns: KenBurnsMotion,
}

impl VideoClip {
    pub fn is_image(&self) -> bool {
        self.kind.eq_ignore_ascii_case("image")
    }

    pub fn effective_duration_ms(&self) -> u64 {
        let raw_ms = self.out_ms.saturating_sub(self.in_ms);
        let speed = if self.speed.is_finite() && self.speed > 0.0 {
            self.speed.clamp(0.25, 4.0) as f64
        } else {
            1.0
        };
        ((raw_ms as f64) / speed).round().max(1.0) as u64
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoMediaRef {
    pub media_id: String,
    pub file_name: String,
    pub media_type: String,
    pub bytes: u64,
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoCapabilityStatus {
    pub configured: bool,
    pub available: Option<bool>,
    pub reason: Option<String>,
    pub observed_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VideoExportFormat {
    Mp4,
    Webm,
}

impl VideoExportFormat {
    pub fn parse(value: &str) -> Result<Self, VideoServiceError> {
        match value.to_ascii_lowercase().as_str() {
            "mp4" => Ok(Self::Mp4),
            "webm" => Ok(Self::Webm),
            _ => Err(VideoServiceError::InvalidRequest(
                "format must be mp4 or webm".into(),
            )),
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    fn media_type(self) -> &'static str {
        match self {
            Self::Mp4 => "video/mp4",
            Self::Webm => "video/webm",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VideoEdit {
    Trim {
        clip_id: String,
        start_ms: u64,
        end_ms: u64,
    },
    Split {
        clip_id: String,
        at_ms: u64,
    },
    Reorder {
        clip_id: String,
        to_index: usize,
    },
    Delete {
        clip_id: String,
    },
    Zoom {
        scale: f32,
    },
    SetEffects {
        clip_id: String,
        effects: VideoEffect,
    },
    SetTransition {
        clip_id: String,
        transition: Option<VideoTransition>,
    },
    SetSpeed {
        clip_id: String,
        speed: f32,
    },
    SetVolume {
        clip_id: String,
        volume: f32,
    },
    SetKenBurns {
        clip_id: String,
        motion: KenBurnsMotion,
    },
    SetClipDuration {
        clip_id: String,
        duration_ms: u64,
    },
    AddOverlay {
        overlay: VideoTextOverlay,
    },
    UpdateOverlay {
        overlay: VideoTextOverlay,
    },
    RemoveOverlay {
        overlay_id: String,
    },
    AddAudio {
        audio: VideoAudioClip,
    },
    RemoveAudio {
        audio_id: String,
    },
    SetCanvasSpec {
        spec: VideoCanvasSpec,
    },
    DuplicateClip {
        #[serde(alias = "clip_id")]
        clip_id: String,
    },
    SetClipMute {
        #[serde(alias = "clip_id")]
        clip_id: String,
        muted: bool,
    },
    MoveOverlay {
        #[serde(alias = "overlay_id")]
        overlay_id: String,
        #[serde(alias = "start_ms")]
        start_ms: u64,
        #[serde(alias = "end_ms")]
        end_ms: u64,
    },
    UpdateAudio {
        audio: VideoAudioClip,
    },
    AddPip {
        pip: VideoPipClip,
    },
    UpdatePip {
        pip: VideoPipClip,
    },
    RemovePip {
        #[serde(alias = "pip_id")]
        pip_id: String,
    },
    ImportSrt {
        srt: String,
        #[serde(default)]
        replace: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoProjectCreateRequest {
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddVideoClipRequest {
    pub media_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoExportRequest {
    pub format: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectDocument {
    #[serde(rename = "v", alias = "version")]
    version: u8,
    zoom: f32,
    clips: Vec<VideoClip>,
    #[serde(default)]
    pip_clips: Vec<VideoPipClip>,
    #[serde(default)]
    overlays: Vec<VideoTextOverlay>,
    #[serde(default)]
    audio_clips: Vec<VideoAudioClip>,
    #[serde(default)]
    canvas: VideoCanvasSpec,
}

#[derive(Clone, Debug)]
struct MediaRecord {
    id: String,
    stored_name: String,
    file_name: String,
    extension: String,
    media_type: String,
    byte_len: u64,
    duration_ms: Option<u64>,
    kind: String,
}

#[derive(Clone, Debug)]
struct MediaProbe {
    duration_ms: u64,
    width: u32,
    height: u32,
    has_audio: bool,
}

#[derive(Clone, Debug)]
struct OverlayRenderSpec {
    overlay: VideoTextOverlay,
    text_file: PathBuf,
}

#[derive(Debug)]
struct ProgramOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStripFrame {
    pub t_ms: u64,
    pub clip_id: String,
    pub jpeg_base64: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStripImageClip {
    pub clip_id: String,
    pub media_id: String,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub ken_burns: String,
    pub jpeg_base64: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPreviewStrip {
    pub project_id: String,
    pub updated_at: String,
    pub total_duration_ms: u64,
    pub fps: u32,
    pub edge: u32,
    pub frames: Vec<PreviewStripFrame>,
    pub image_clips: Vec<PreviewStripImageClip>,
}

#[derive(Default)]
struct PreviewStripCache {
    entries: Vec<(String, ProjectPreviewStrip)>,
}

impl PreviewStripCache {
    fn get(&mut self, key: &str) -> Option<ProjectPreviewStrip> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos);
        let value = entry.1.clone();
        self.entries.push(entry);
        Some(value)
    }

    fn insert(&mut self, key: String, value: ProjectPreviewStrip) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        if self.entries.len() >= PREVIEW_STRIP_CACHE_CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((key, value));
    }

    fn invalidate_project(&mut self, project_id: &str) {
        let prefix = format!("{project_id}:");
        self.entries.retain(|(k, _)| !k.starts_with(&prefix));
    }
}

#[derive(Clone, Debug)]
struct ProjectSnapshot {
    name: String,
    zoom: f32,
    clips: Vec<VideoClip>,
    pip_clips: Vec<VideoPipClip>,
    overlays: Vec<VideoTextOverlay>,
    audio_clips: Vec<VideoAudioClip>,
    canvas: VideoCanvasSpec,
    updated_at: String,
}

impl ProjectSnapshot {
    fn from_project(project: &VideoProject) -> Self {
        Self {
            name: project.name.clone(),
            zoom: project.zoom,
            clips: project.clips.clone(),
            pip_clips: project.pip_clips.clone(),
            overlays: project.overlays.clone(),
            audio_clips: project.audio_clips.clone(),
            canvas: project.canvas.clone(),
            updated_at: project.updated_at.clone(),
        }
    }

    fn apply_to(&self, project: &mut VideoProject) {
        project.name = self.name.clone();
        project.zoom = self.zoom;
        project.clips = self.clips.clone();
        project.pip_clips = self.pip_clips.clone();
        project.overlays = self.overlays.clone();
        project.audio_clips = self.audio_clips.clone();
        project.canvas = self.canvas.clone();
        project.updated_at = self.updated_at.clone();
    }
}

#[derive(Clone, Debug, Default)]
struct ProjectHistory {
    undo_stack: VecDeque<ProjectSnapshot>,
    redo_stack: VecDeque<ProjectSnapshot>,
}

impl ProjectHistory {
    fn push_undo(&mut self, snapshot: ProjectSnapshot) {
        if self.undo_stack.len() >= MAX_UNDO_STEPS {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
        self.redo_stack.clear();
    }

    fn peek_undo(&self) -> Option<&ProjectSnapshot> {
        self.undo_stack.back()
    }

    fn commit_undo(&mut self, current: ProjectSnapshot) {
        if self.undo_stack.pop_back().is_some() {
            if self.redo_stack.len() >= MAX_UNDO_STEPS {
                self.redo_stack.pop_front();
            }
            self.redo_stack.push_back(current);
        }
    }

    fn peek_redo(&self) -> Option<&ProjectSnapshot> {
        self.redo_stack.back()
    }

    fn commit_redo(&mut self, current: ProjectSnapshot) {
        if self.redo_stack.pop_back().is_some() {
            if self.undo_stack.len() >= MAX_UNDO_STEPS {
                self.undo_stack.pop_front();
            }
            self.undo_stack.push_back(current);
        }
    }

    fn counts(&self) -> (usize, usize) {
        (self.undo_stack.len(), self.redo_stack.len())
    }
}

fn apply_history_counts(project: &mut VideoProject, undo_count: usize, redo_count: usize) {
    project.can_undo = undo_count > 0;
    project.can_redo = redo_count > 0;
    project.undo_count = undo_count;
    project.redo_count = redo_count;
}

pub struct VideoService {
    data_dir: PathBuf,
    media_dir: PathBuf,
    export_dir: PathBuf,
    db: Mutex<Connection>,
    thumbnail_lock: Mutex<()>,
    config: VideoConfig,
    hw_info: OnceLock<VideoHardwareInfo>,
    preview_strip_cache: Mutex<PreviewStripCache>,
    history: Mutex<HashMap<String, ProjectHistory>>,
}

impl VideoService {
    /// Opens the Studio SQLite database and app-owned video directories.
    pub fn open_at(
        data_dir: impl Into<PathBuf>,
        config: VideoConfig,
    ) -> Result<Self, VideoServiceError> {
        if config.max_media_bytes == 0
            || config.max_media_bytes > i64::MAX as u64
            || config.command_timeout_ms == 0
            || config.command_timeout_ms > 24 * 60 * 60 * 1000
        {
            return Err(VideoServiceError::InvalidRequest(
                "media limit must fit SQLite and command timeout must be between 1 ms and 24 hours"
                    .into(),
            ));
        }
        let data_dir = data_dir.into();
        fs::create_dir_all(&data_dir)?;
        let data_dir = data_dir.canonicalize()?;
        let video_dir = data_dir.join("video");
        let media_dir = video_dir.join("media");
        let export_dir = video_dir.join("exports");
        fs::create_dir_all(&media_dir)?;
        fs::create_dir_all(&export_dir)?;
        let media_dir = media_dir.canonicalize()?;
        let export_dir = export_dir.canonicalize()?;
        let db = Connection::open(data_dir.join("studio.sqlite3"))?;
        db.execute_batch(
            r#"CREATE TABLE IF NOT EXISTS projects (
               id TEXT PRIMARY KEY NOT NULL,
               title TEXT NOT NULL,
               project_json TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS video_assets (
               id TEXT PRIMARY KEY NOT NULL,
               stored_name TEXT NOT NULL UNIQUE,
               file_name TEXT NOT NULL,
               extension TEXT NOT NULL,
               media_type TEXT NOT NULL,
               byte_len INTEGER NOT NULL,
               duration_ms INTEGER,
               kind TEXT NOT NULL,
               created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS video_export_jobs (
               id TEXT PRIMARY KEY NOT NULL,
               request_id TEXT NOT NULL UNIQUE,
               project_id TEXT NOT NULL,
               format TEXT NOT NULL,
               state TEXT NOT NULL,
               receipt_json TEXT NOT NULL,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );
             UPDATE video_export_jobs SET state = trim(state, '"') WHERE state LIKE '"%"';
            "#,
        )?;
        ensure_export_progress_column(&db)?;
        Ok(Self {
            data_dir,
            media_dir,
            export_dir,
            db: Mutex::new(db),
            thumbnail_lock: Mutex::new(()),
            config,
            hw_info: OnceLock::new(),
            preview_strip_cache: Mutex::new(PreviewStripCache::default()),
            history: Mutex::new(HashMap::new()),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns the configured FFmpeg executable path (or `"ffmpeg"` from `PATH`).
    pub fn ffmpeg_bin_path(&self) -> PathBuf {
        self.ffmpeg_path()
    }

    /// Returns live-probed GPU hardware H.264 encoder info (cached after first probe).
    pub fn hardware_info(&self) -> VideoHardwareInfo {
        self.hw_info
            .get_or_init(|| video_hw::probe_hardware_encoders(&self.ffmpeg_path()))
            .clone()
    }

    pub fn capability(&self) -> VideoCapabilityStatus {
        let observed_at = Utc::now().to_rfc3339();
        let ffmpeg = run_program(
            &self.ffmpeg_path(),
            &[OsString::from("-version")],
            self.config.command_timeout_ms,
        );
        let ffprobe = run_program(
            &self.ffprobe_path(),
            &[OsString::from("-version")],
            self.config.command_timeout_ms,
        );
        let (available, reason) = match (ffmpeg, ffprobe) {
            (Ok(a), Ok(b)) if a.status.success() && b.status.success() => (Some(true), None),
            (Err(VideoServiceError::ToolUnavailable), _)
            | (_, Err(VideoServiceError::ToolUnavailable)) => (
                Some(false),
                Some("FFmpeg and ffprobe must be installed or configured".into()),
            ),
            (Err(VideoServiceError::ToolTimeout), _) | (_, Err(VideoServiceError::ToolTimeout)) => {
                (
                    Some(false),
                    Some("FFmpeg capability check timed out".into()),
                )
            }
            _ => (
                Some(false),
                Some("FFmpeg or ffprobe capability check failed".into()),
            ),
        };
        VideoCapabilityStatus {
            configured: true,
            available,
            reason,
            observed_at: Some(observed_at),
        }
    }

    pub fn list_projects(&self) -> Result<Vec<VideoProject>, VideoServiceError> {
        let db = self.db()?;
        let mut statement = db.prepare(
            "SELECT id,title,project_json,updated_at FROM projects ORDER BY updated_at DESC,id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let raw = rows.collect::<Result<Vec<_>, _>>()?;
        let mut projects = raw
            .into_iter()
            .map(|(id, name, json, updated)| decode_project(&id, &name, &json, &updated))
            .collect::<Result<Vec<_>, _>>()?;
        let history = self.history()?;
        for project in &mut projects {
            let (undo_count, redo_count) = history
                .get(&project.id)
                .map(ProjectHistory::counts)
                .unwrap_or((0, 0));
            apply_history_counts(project, undo_count, redo_count);
        }
        Ok(projects)
    }

    pub fn get_project(&self, project_id: &str) -> Result<VideoProject, VideoServiceError> {
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        self.attach_history_meta(&mut project)?;
        Ok(project)
    }

    pub fn create_project(&self, name: &str) -> Result<VideoProject, VideoServiceError> {
        let name = validate_project_name(name)?;
        let id = Uuid::new_v4().to_string();
        let updated_at = Utc::now().to_rfc3339();
        let canvas = VideoCanvasSpec::default();
        let document = ProjectDocument {
            version: 1,
            zoom: 60.0,
            clips: Vec::new(),
            pip_clips: Vec::new(),
            overlays: Vec::new(),
            audio_clips: Vec::new(),
            canvas: canvas.clone(),
        };
        let encoded = serde_json::to_string(&document)?;
        let db = self.db()?;
        db.execute(
            "INSERT INTO projects(id,title,project_json,updated_at) VALUES(?1,?2,?3,?4)",
            params![id, name, encoded, updated_at],
        )?;
        let mut project = VideoProject {
            id,
            name: name.to_owned(),
            zoom: 60.0,
            clips: Vec::new(),
            pip_clips: Vec::new(),
            overlays: Vec::new(),
            audio_clips: Vec::new(),
            canvas,
            updated_at,
            can_undo: false,
            can_redo: false,
            undo_count: 0,
            redo_count: 0,
        };
        self.attach_history_meta(&mut project)?;
        Ok(project)
    }

    pub fn delete_project(&self, project_id: &str) -> Result<bool, VideoError> {
        if Uuid::parse_str(project_id).is_err() {
            return Ok(false);
        }
        let db = self.db()?;
        let changed = db.execute("DELETE FROM projects WHERE id=?1", [project_id])?;
        if changed > 0 {
            if let Ok(mut history) = self.history.lock() {
                history.remove(project_id);
            }
            self.invalidate_preview_cache(project_id);
        }
        Ok(changed > 0)
    }

    /// Copies an uploaded, user-selected media stream (video, image, or audio) into app-owned storage.
    /// The caller must not pass a source path from an HTTP body; upload bytes instead.
    pub fn import_media<R: Read>(
        &self,
        filename: &str,
        reader: R,
    ) -> Result<VideoMediaRef, VideoServiceError> {
        let (file_name, extension, media_type) = validate_media_filename(filename)?;
        let (id, byte_len) =
            self.write_media_stream(&file_name, &extension, &media_type, None, reader)?;
        Ok(VideoMediaRef {
            media_id: id,
            file_name,
            media_type,
            bytes: byte_len,
            duration_ms: None,
            width: None,
            height: None,
        })
    }

    /// Copies a trusted local video file (e.g., from cloud video generation or HTML animation renderer)
    /// into app-owned storage, probes its duration & dimensions with ffprobe, and registers it in `video_assets`.
    pub fn register_external_video_file(
        &self,
        source_path: &Path,
        name: &str,
    ) -> Result<VideoAssetRecord, VideoError> {
        let meta = fs::metadata(source_path).map_err(|_| VideoServiceError::InvalidMedia)?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > self.config.max_media_bytes {
            return Err(VideoServiceError::InvalidMedia);
        }
        let candidate_name = resolve_named_file(source_path, name);
        let (file_name, extension, media_type) = validate_video_filename(&candidate_name)?;
        let probe = self.probe_media(source_path)?;
        let file = File::open(source_path)?;
        let (id, byte_len) = self.write_media_stream(
            &file_name,
            &extension,
            &media_type,
            Some(probe.duration_ms),
            file,
        )?;
        Ok(VideoAssetRecord {
            media_id: id,
            file_name,
            media_type,
            bytes: byte_len,
            duration_ms: Some(probe.duration_ms),
            width: Some(probe.width),
            height: Some(probe.height),
        })
    }

    /// Copies a trusted local image file (PNG/JPG/WebP) into app-owned storage, verifies its
    /// dimensions, and registers it in `video_assets` so it can be attached as a timeline clip.
    pub fn register_image_asset(
        &self,
        source_path: &Path,
        name: &str,
    ) -> Result<VideoAssetRecord, VideoError> {
        let meta = fs::metadata(source_path).map_err(|_| VideoServiceError::InvalidMedia)?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > self.config.max_media_bytes {
            return Err(VideoServiceError::InvalidMedia);
        }
        let candidate_name = resolve_named_file(source_path, name);
        let (file_name, extension, media_type) = validate_image_filename(&candidate_name)?;
        let (width, height) = read_image_dimensions(source_path)?;
        let file = File::open(source_path)?;
        let (id, byte_len) =
            self.write_media_stream(&file_name, &extension, &media_type, None, file)?;
        Ok(VideoAssetRecord {
            media_id: id,
            file_name,
            media_type,
            bytes: byte_len,
            duration_ms: None,
            width: Some(width),
            height: Some(height),
        })
    }

    /// Attaches a registered image asset onto a project's main track with a target display duration and Ken Burns motion.
    pub fn attach_image_clip(
        &self,
        project_id: &str,
        media_id: &str,
        duration_ms: u64,
        ken_burns: KenBurnsMotion,
    ) -> Result<VideoProject, VideoError> {
        if !(100..=MAX_DURATION_MS).contains(&duration_ms) {
            return Err(VideoServiceError::InvalidRequest(
                "image clip duration_ms must be between 100 and 7 days".into(),
            ));
        }
        let media = self.media_record(media_id)?;
        if !is_image_extension(&media.extension) {
            return Err(VideoServiceError::InvalidRequest(
                "selected media asset is not a supported image".into(),
            ));
        }
        let path = self.asset_path(&media)?;
        let _ = read_image_dimensions(&path)?;
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        if project.clips.len() >= MAX_CLIPS {
            return Err(VideoServiceError::InvalidRequest(
                "project clip limit reached".into(),
            ));
        }
        let before = ProjectSnapshot::from_project(&project);
        project.clips.push(VideoClip {
            id: Uuid::new_v4().to_string(),
            media_id: media.id,
            name: media.file_name,
            source_duration_ms: duration_ms,
            in_ms: 0,
            out_ms: duration_ms,
            kind: "image".to_owned(),
            speed: 1.0,
            volume: 1.0,
            muted: false,
            effects: VideoEffect::default(),
            transition_in: None,
            ken_burns,
        });
        save_project(&db, &mut project)?;
        self.record_undo_snapshot(&mut project, before)?;
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    /// Registers image / transparent sticker bytes in `video_assets` and appends a V2 `VideoPipClip`
    /// onto `project.pip_clips` while recording an Undo snapshot.
    pub fn attach_gallery_pip(
        &self,
        project_id: &str,
        name: &str,
        image_bytes: &[u8],
        media_type: &str,
        start_ms: u64,
        duration_ms: u64,
    ) -> Result<VideoProject, VideoServiceError> {
        if image_bytes.is_empty() || image_bytes.len() as u64 > self.config.max_media_bytes {
            return Err(VideoServiceError::InvalidRequest(if image_bytes.is_empty() {
                "PiP image bytes are empty".into()
            } else {
                "PiP image exceeds the configured byte limit".into()
            }));
        }
        if start_ms > MAX_DURATION_MS
            || !(100..=MAX_DURATION_MS).contains(&duration_ms)
            || start_ms.saturating_add(duration_ms) > MAX_DURATION_MS
        {
            return Err(VideoServiceError::InvalidRequest(
                "PiP clip start_ms and duration_ms must be valid within 7 days".into(),
            ));
        }

        let (extension, canonical_mime) = resolve_gallery_pip_format(media_type, image_bytes)?;
        let reader = image::ImageReader::new(Cursor::new(image_bytes))
            .with_guessed_format()
            .map_err(|_| VideoServiceError::InvalidMedia)?;
        let (w, h) = reader
            .into_dimensions()
            .map_err(|_| VideoServiceError::InvalidMedia)?;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(VideoServiceError::InvalidMedia);
        }

        let clean_name = sanitize_pip_display_name(name, extension);
        let file_name = ensure_extension_for_name(&clean_name, extension);

        // Pre-validate target project exists and has capacity before writing media asset.
        {
            let db = self.db()?;
            let existing = load_project(&db, project_id)?;
            if existing.pip_clips.len() >= MAX_PIP_CLIPS {
                return Err(VideoServiceError::InvalidRequest(
                    "project PiP clip limit reached".into(),
                ));
            }
        }

        let (media_id, _) = self.write_media_stream(
            &file_name,
            extension,
            canonical_mime,
            None,
            Cursor::new(image_bytes),
        )?;

        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        if project.pip_clips.len() >= MAX_PIP_CLIPS {
            return Err(VideoServiceError::InvalidRequest(
                "project PiP clip limit reached".into(),
            ));
        }
        let before = ProjectSnapshot::from_project(&project);
        let pip = VideoPipClip {
            id: Uuid::new_v4().to_string(),
            name: clean_name,
            media_id,
            start_ms,
            duration_ms,
            x_norm: 0.5,
            y_norm: 0.5,
            scale: 0.35,
            opacity: 1.0,
            keyframes: Vec::new(),
        };
        validate_pip_clip(&pip)?;
        project.pip_clips.push(pip);
        save_project(&db, &mut project)?;
        self.record_undo_snapshot(&mut project, before)?;
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    /// Parses standard `.srt` subtitle content into `VideoTextOverlay` entries.
    pub fn parse_srt_to_overlays(srt: &str) -> Vec<VideoTextOverlay> {
        parse_srt_to_overlays(srt)
    }

    /// Exports `VideoTextOverlay` entries as standard `.srt` subtitle text.
    pub fn export_overlays_to_srt(overlays: &[VideoTextOverlay]) -> String {
        export_overlays_to_srt(overlays)
    }

    /// Imports an audio file (mp3/wav/aac/m4a/ogg/flac), probes duration via ffprobe,
    /// stores it under `video/media/{uuid}.{ext}`, and registers it in `video_assets`.
    pub fn import_audio_file(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<VideoAssetRecord, VideoError> {
        let (file_name, extension, media_type) = validate_audio_filename(filename)?;
        if bytes.is_empty() || bytes.len() as u64 > self.config.max_media_bytes {
            return Err(VideoServiceError::InvalidRequest(if bytes.is_empty() {
                "audio upload is empty".into()
            } else {
                "audio upload exceeds the configured byte limit".into()
            }));
        }
        let id = Uuid::new_v4().to_string();
        let stored_name = format!("{id}.{extension}");
        let temp_name = format!("{id}.part.{extension}");
        let temp_path = self.media_dir.join(&temp_name);
        let final_path = self.media_dir.join(&stored_name);

        let write_result = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp_path, &final_path)
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&temp_path);
            let _ = fs::remove_file(&final_path);
            return Err(err.into());
        }

        let duration_ms = match self.probe_audio(&final_path) {
            Ok(ms) => ms,
            Err(err) => {
                let _ = fs::remove_file(&final_path);
                return Err(err);
            }
        };

        let insert = self.db()?.execute(
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'media',?8)",
            params![
                id,
                stored_name,
                file_name,
                extension,
                media_type,
                bytes.len() as i64,
                duration_ms as i64,
                Utc::now().to_rfc3339()
            ],
        );
        if let Err(err) = insert {
            let _ = fs::remove_file(&final_path);
            return Err(err.into());
        }

        Ok(VideoAssetRecord {
            media_id: id,
            file_name,
            media_type,
            bytes: bytes.len() as u64,
            duration_ms: Some(duration_ms),
            width: None,
            height: None,
        })
    }

    /// Probes the uploaded media with ffprobe and appends it to a project in timeline order.
    /// If the media asset is a supported image, attaches it as a 4-second static image clip.
    pub fn add_clip(
        &self,
        project_id: &str,
        media_id: &str,
    ) -> Result<VideoProject, VideoServiceError> {
        let media = self.media_record(media_id)?;
        if is_image_extension(&media.extension) {
            return self.attach_image_clip(
                project_id,
                media_id,
                DEFAULT_IMAGE_CLIP_DURATION_MS,
                KenBurnsMotion::None,
            );
        }
        if !is_video_extension(&media.extension) {
            return Err(VideoServiceError::InvalidMedia);
        }
        let path = self.asset_path(&media)?;
        let probe = self.probe_media(&path)?;
        let db = self.db()?;
        db.execute(
            "UPDATE video_assets SET duration_ms=?2 WHERE id=?1",
            params![media.id, probe.duration_ms as i64],
        )?;
        let mut project = load_project(&db, project_id)?;
        if project.clips.len() >= MAX_CLIPS {
            return Err(VideoServiceError::InvalidRequest(
                "project clip limit reached".into(),
            ));
        }
        let before = ProjectSnapshot::from_project(&project);
        project.clips.push(VideoClip {
            id: Uuid::new_v4().to_string(),
            media_id: media.id,
            name: media.file_name,
            source_duration_ms: probe.duration_ms,
            in_ms: 0,
            out_ms: probe.duration_ms,
            kind: "video".to_owned(),
            speed: 1.0,
            volume: 1.0,
            muted: false,
            effects: VideoEffect::default(),
            transition_in: None,
            ken_burns: KenBurnsMotion::None,
        });
        save_project(&db, &mut project)?;
        self.record_undo_snapshot(&mut project, before)?;
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    pub fn edit_project(
        &self,
        project_id: &str,
        edit: VideoEdit,
    ) -> Result<VideoProject, VideoServiceError> {
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        let before = ProjectSnapshot::from_project(&project);
        apply_edit_to_project(&mut project, edit)?;
        save_project(&db, &mut project)?;
        self.record_undo_snapshot(&mut project, before)?;
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    /// Atomically applies a batch of edits to a project under a single lock and records one Undo snapshot.
    /// If any edit fails, nothing is persisted.
    pub fn apply_edits(
        &self,
        project_id: &str,
        edits: Vec<VideoEdit>,
    ) -> Result<VideoProject, VideoServiceError> {
        if edits.is_empty() {
            return self.get_project(project_id);
        }
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        let before = ProjectSnapshot::from_project(&project);
        for edit in edits {
            apply_edit_to_project(&mut project, edit)?;
        }
        save_project(&db, &mut project)?;
        self.record_undo_snapshot(&mut project, before)?;
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    pub fn undo_project(&self, project_id: &str) -> Result<VideoProject, VideoServiceError> {
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        let current = ProjectSnapshot::from_project(&project);
        let target = {
            let history = self.history()?;
            history
                .get(&project.id)
                .and_then(ProjectHistory::peek_undo)
                .cloned()
        }
        .ok_or_else(|| {
            VideoServiceError::InvalidRequest("当前没有可撤回的编辑记录".into())
        })?;
        target.apply_to(&mut project);
        save_project(&db, &mut project)?;
        let (undo_count, redo_count) = {
            let mut history = self.history()?;
            let entry = history.entry(project.id.clone()).or_default();
            entry.commit_undo(current);
            entry.counts()
        };
        apply_history_counts(&mut project, undo_count, redo_count);
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    pub fn redo_project(&self, project_id: &str) -> Result<VideoProject, VideoServiceError> {
        let db = self.db()?;
        let mut project = load_project(&db, project_id)?;
        let current = ProjectSnapshot::from_project(&project);
        let target = {
            let history = self.history()?;
            history
                .get(&project.id)
                .and_then(ProjectHistory::peek_redo)
                .cloned()
        }
        .ok_or_else(|| {
            VideoServiceError::InvalidRequest("当前没有可恢复的编辑记录".into())
        })?;
        target.apply_to(&mut project);
        save_project(&db, &mut project)?;
        let (undo_count, redo_count) = {
            let mut history = self.history()?;
            let entry = history.entry(project.id.clone()).or_default();
            entry.commit_redo(current);
            entry.counts()
        };
        apply_history_counts(&mut project, undo_count, redo_count);
        self.invalidate_preview_cache(project_id);
        Ok(project)
    }

    /// Extracts a preview JPEG frame at timeline position `at_ms` (scaled to max `edge`),
    /// caching results on disk for responsive desktop playhead scrubbing.
    pub fn extract_project_frame(
        &self,
        project_id: &str,
        at_ms: u64,
        edge: u32,
    ) -> Result<Vec<u8>, VideoError> {
        let edge = edge.clamp(64, 1920);
        let project = self.get_project(project_id)?;
        if project.clips.is_empty() {
            return Err(VideoServiceError::InvalidRequest(
                "project has no clips to preview".into(),
            ));
        }

        let (clip, source_offset_ms) =
            locate_clip_at_timeline_ms(&project.clips, project.canvas.fps, at_ms);
        let media = self.media_record(&clip.media_id)?;
        let source_path = self.asset_path(&media)?;

        let cache_dir = self.data_dir.join("video").join("frame-cache");
        let is_image = clip.is_image() || is_image_extension(&media.extension);
        let cache_key = if is_image {
            format!("img-{}-{edge}.jpg", clip.media_id)
        } else {
            let bucket_ms = (source_offset_ms / 100) * 100;
            format!("vid-{}-{bucket_ms}-{edge}.jpg", clip.media_id)
        };
        let cache_path = cache_dir.join(cache_key);

        if let Some(cached) = read_bounded_cache(&cache_path, MAX_PREVIEW_FRAME_BYTES)? {
            return Ok(cached);
        }

        let bytes = if is_image {
            render_image_preview_jpeg(&source_path, edge)?
        } else {
            self.extract_video_frame_jpeg(&source_path, source_offset_ms, edge)?
        };

        let _ = write_bounded_cache(&cache_path, &bytes, MAX_PREVIEW_FRAME_BYTES);
        Ok(bytes)
    }

    /// Extracts a batched preview strip for the whole project timeline:
    /// - Static image clips are served directly from disk-cached JPEG renders (zero FFmpeg invocations).
    /// - Video clips are decoded in a single FFmpeg `image2pipe` MJPEG pass per clip and split in-memory.
    /// - The assembled strip is cached in-memory by `(project_id, updated_at, fps, edge, max_frames)`.
    pub fn extract_project_preview_strip(
        &self,
        project_id: &str,
        fps: u32,
        edge: u32,
        max_frames: usize,
    ) -> Result<ProjectPreviewStrip, VideoServiceError> {
        let fps = if fps == 0 {
            DEFAULT_PREVIEW_STRIP_FPS
        } else {
            fps.clamp(4, 24)
        };
        let edge = if edge == 0 {
            DEFAULT_PREVIEW_STRIP_EDGE
        } else {
            edge.clamp(240, 720)
        };
        let max_frames = if max_frames == 0 {
            DEFAULT_PREVIEW_STRIP_MAX_FRAMES
        } else {
            max_frames.clamp(16, 240)
        };

        let project = self.get_project(project_id)?;
        let cache_key = format!(
            "{}:{}:{fps}:{edge}:{max_frames}",
            project.id, project.updated_at
        );
        if let Ok(mut cache) = self.preview_strip_cache.lock() {
            if let Some(hit) = cache.get(&cache_key) {
                return Ok(hit);
            }
        }

        if project.clips.is_empty() {
            let empty = ProjectPreviewStrip {
                project_id: project.id,
                updated_at: project.updated_at,
                total_duration_ms: 0,
                fps,
                edge,
                frames: Vec::new(),
                image_clips: Vec::new(),
            };
            if let Ok(mut cache) = self.preview_strip_cache.lock() {
                cache.insert(cache_key, empty.clone());
            }
            return Ok(empty);
        }

        let layout = compute_timeline_layout(&project.clips, project.canvas.fps);
        let mut planned = Vec::with_capacity(project.clips.len());
        let mut total_video_ms: u64 = 0;

        for (clip, slot) in project.clips.iter().zip(layout.clips.iter()) {
            let media = self.media_record(&clip.media_id)?;
            let source_path = self.asset_path(&media)?;
            let is_image = clip.is_image() || is_image_extension(&media.extension);
            if !is_image {
                total_video_ms = total_video_ms.saturating_add(slot.effective_duration_ms);
            }

            planned.push((
                clip,
                slot.start_ms,
                slot.effective_duration_ms,
                source_path,
                is_image,
            ));
        }
        let total_duration_ms = layout.total_ms;

        // If total video duration at requested `fps` exceeds `max_frames`, downscale sampling
        // rate proportionally so frames still cover the entire timeline instead of truncating the tail.
        let requested_video_frames = (total_video_ms as f64 / 1000.0) * (fps as f64);
        let sample_fps: f64 = if total_video_ms > 0 && requested_video_frames > max_frames as f64 {
            ((max_frames as f64) / (total_video_ms as f64 / 1000.0))
                .min(fps as f64)
                .max(0.5)
        } else {
            fps as f64
        };
        let exact_integer_fps = (sample_fps - fps as f64).abs() < 1e-6;

        let cache_dir = self.data_dir.join("video").join("frame-cache");
        let img_edge = edge.max(640);
        let mut frames = Vec::new();
        let mut image_clips = Vec::new();

        for (clip, clip_start, eff_dur, source_path, is_image) in planned {
            if is_image {
                let cache_path = cache_dir.join(format!("img-{}-{img_edge}.jpg", clip.media_id));
                let bytes = match read_bounded_cache(&cache_path, MAX_PREVIEW_FRAME_BYTES)? {
                    Some(cached) => cached,
                    None => {
                        let rendered = render_image_preview_jpeg(&source_path, img_edge)?;
                        let _ =
                            write_bounded_cache(&cache_path, &rendered, MAX_PREVIEW_FRAME_BYTES);
                        rendered
                    }
                };
                image_clips.push(PreviewStripImageClip {
                    clip_id: clip.id.clone(),
                    media_id: clip.media_id.clone(),
                    start_ms: clip_start,
                    duration_ms: eff_dur,
                    ken_burns: ken_burns_slug(clip.ken_burns).to_owned(),
                    jpeg_base64: BASE64.encode(&bytes),
                });
            } else {
                let remaining = max_frames.saturating_sub(frames.len());
                if remaining == 0 {
                    continue;
                }
                let clip_budget = (((eff_dur as f64 / 1000.0) * sample_fps).ceil() as usize)
                    .saturating_add(1)
                    .clamp(1, remaining);
                let clip_frames = self.extract_clip_mjpeg_frames(
                    &source_path,
                    clip,
                    sample_fps,
                    edge,
                    clip_budget,
                )?;
                for (idx, jpeg) in clip_frames.into_iter().take(remaining).enumerate() {
                    let local_ms = if exact_integer_fps {
                        (idx as u64).saturating_mul(1000) / (fps as u64)
                    } else {
                        ((idx as f64) * 1000.0 / sample_fps).round().max(0.0) as u64
                    };
                    let t_ms = clip_start.saturating_add(local_ms.min(eff_dur.saturating_sub(1)));
                    frames.push(PreviewStripFrame {
                        t_ms,
                        clip_id: clip.id.clone(),
                        jpeg_base64: BASE64.encode(&jpeg),
                    });
                }
            }
        }

        let strip = ProjectPreviewStrip {
            project_id: project.id,
            updated_at: project.updated_at,
            total_duration_ms,
            fps,
            edge,
            frames,
            image_clips,
        };
        if let Ok(mut cache) = self.preview_strip_cache.lock() {
            cache.insert(cache_key, strip.clone());
        }
        Ok(strip)
    }

    pub fn enqueue_export(
        &self,
        request_id: Uuid,
        project_id: &str,
        format: &str,
    ) -> Result<(JobReceipt, bool), VideoServiceError> {
        let format = VideoExportFormat::parse(format)?;
        let project = self.get_project(project_id)?;
        if project.clips.is_empty() {
            return Err(VideoServiceError::InvalidRequest(
                "project has no clips to export".into(),
            ));
        }
        let db = self.db()?;
        let existing = db
            .query_row(
                "SELECT project_id,format,receipt_json FROM video_export_jobs WHERE request_id=?1",
                [request_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((old_project, old_format, receipt)) = existing {
            if old_project != project_id || old_format != format.extension() {
                return Err(VideoServiceError::IdempotencyConflict);
            }
            return Ok((serde_json::from_str(&receipt)?, false));
        }
        let job_id = Uuid::new_v4();
        let now = Utc::now().to_rfc3339();
        let receipt = JobReceipt {
            request_id,
            job_id,
            state: JobState::Queued,
            created_at: now.clone(),
            updated_at: now.clone(),
            progress_percent: Some(0),
            error: None,
            artifacts: Vec::new(),
        };
        let encoded = serde_json::to_string(&receipt)?;
        db.execute(
            "INSERT INTO video_export_jobs(id,request_id,project_id,format,state,receipt_json,created_at,updated_at,progress_percent) VALUES(?1,?2,?3,?4,'queued',?5,?6,?6,0)",
            params![job_id.to_string(), request_id.to_string(), project_id, format.extension(), encoded, now],
        )?;
        Ok((receipt, true))
    }

    /// Worker entry point. The HTTP handler should invoke this with spawn_blocking.
    pub fn run_export_job(&self, job_id: Uuid) -> Result<JobReceipt, VideoServiceError> {
        let Some((project_id, format, mut receipt)) = self.claim_export_job(job_id)? else {
            return self
                .get_export_job(job_id)?
                .ok_or(VideoServiceError::ExportJobNotFound);
        };
        let result = self.render_project(
            &project_id,
            VideoExportFormat::parse(&format)?,
            Some(job_id),
        );
        match result {
            Ok(asset) => {
                receipt.state = JobState::Succeeded;
                receipt.progress_percent = Some(100);
                receipt.artifacts.push(asset);
            }
            Err(error) => {
                receipt.state = JobState::Failed;
                receipt.progress_percent = None;
                receipt.error = Some(to_api_error(&error));
            }
        }
        receipt.updated_at = Utc::now().to_rfc3339();
        self.save_export_receipt(job_id, &receipt)?;
        Ok(receipt)
    }

    pub fn get_export_job(&self, job_id: Uuid) -> Result<Option<JobReceipt>, VideoServiceError> {
        let db = self.db()?;
        let encoded = db
            .query_row(
                "SELECT receipt_json FROM video_export_jobs WHERE id=?1",
                [job_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        encoded
            .map(|value| serde_json::from_str(&value).map_err(VideoServiceError::from))
            .transpose()
    }

    /// Resolves a registered app-owned media/export asset without exposing its path in API data.
    pub fn video_asset_path(
        &self,
        asset_id: Uuid,
    ) -> Result<Option<(PathBuf, String)>, VideoServiceError> {
        let record = {
            let db = self.db()?;
            load_asset(&db, &asset_id.to_string())?
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let path = self.asset_path(&record)?;
        Ok(Some((path, record.media_type)))
    }

    /// Returns 48 kHz 16-bit stereo PCM WAV bytes for a registered audio/video media asset.
    /// Already-WAV assets are returned directly; compressed formats (mp3/aac/m4a/ogg/flac/etc.)
    /// are decoded via FFmpeg (`apply_no_window` + timeout) and cached next to media as `{uuid}.decoded.wav`.
    pub fn decode_audio_media_to_wav(&self, media_id: Uuid) -> Result<Vec<u8>, VideoServiceError> {
        const MAX_DECODED_WAV_BYTES: u64 = 256 * 1024 * 1024;
        let Some((path, media_type)) = self.video_asset_path(media_id)? else {
            return Err(VideoServiceError::MediaNotFound);
        };
        let meta = fs::metadata(&path).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                VideoServiceError::MediaNotFound
            } else {
                VideoServiceError::Io(err)
            }
        })?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(VideoServiceError::MediaNotFound);
        }

        let is_wav_ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"));
        if is_wav_ext && media_type.eq_ignore_ascii_case("audio/wav") {
            if meta.len() > MAX_DECODED_WAV_BYTES {
                return Err(VideoServiceError::InvalidRequest(
                    "decoded WAV exceeds byte limit".into(),
                ));
            }
            let bytes = fs::read(&path)?;
            if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
                return Ok(bytes);
            }
        }

        if !media_type.starts_with("audio/") && !media_type.starts_with("video/") {
            return Err(VideoServiceError::InvalidMedia);
        }

        let cache_path = self.media_dir.join(format!("{media_id}.decoded.wav"));
        if let Ok(cache_meta) = fs::metadata(&cache_path) {
            if cache_meta.is_file()
                && cache_meta.len() >= 44
                && cache_meta.len() <= MAX_DECODED_WAV_BYTES
            {
                if let Ok(cached) = fs::read(&cache_path) {
                    if cached.len() >= 12 && &cached[0..4] == b"RIFF" && &cached[8..12] == b"WAVE" {
                        return Ok(cached);
                    }
                }
            }
        }

        let temp_path = self
            .media_dir
            .join(format!("{media_id}.{}.decoded.part.wav", Uuid::new_v4()));
        let timeout_ms = self.config.command_timeout_ms.min(120_000).max(5_000);
        let args = [
            OsString::from("-y"),
            OsString::from("-hide_banner"),
            OsString::from("-loglevel"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file,crypto,data"),
            OsString::from("-i"),
            path.as_os_str().to_owned(),
            OsString::from("-vn"),
            OsString::from("-ar"),
            OsString::from("48000"),
            OsString::from("-ac"),
            OsString::from("2"),
            OsString::from("-c:a"),
            OsString::from("pcm_s16le"),
            OsString::from("-f"),
            OsString::from("wav"),
            temp_path.as_os_str().to_owned(),
        ];

        let output = run_program(&self.ffmpeg_path(), &args, timeout_ms);
        let output = match output {
            Ok(out) => out,
            Err(err) => {
                let _ = fs::remove_file(&temp_path);
                return Err(err);
            }
        };
        if !output.status.success() {
            let _ = fs::remove_file(&temp_path);
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(VideoServiceError::ToolFailed(if stderr.is_empty() {
                "ffmpeg failed to decode audio to wav".into()
            } else {
                stderr
            }));
        }

        let decoded_meta = match fs::metadata(&temp_path) {
            Ok(m) if m.is_file() && m.len() >= 44 => m,
            _ => {
                let _ = fs::remove_file(&temp_path);
                return Err(VideoServiceError::EmptyOutput);
            }
        };
        if decoded_meta.len() > MAX_DECODED_WAV_BYTES {
            let _ = fs::remove_file(&temp_path);
            return Err(VideoServiceError::InvalidRequest(
                "decoded WAV exceeds byte limit".into(),
            ));
        }

        if fs::rename(&temp_path, &cache_path).is_err() {
            if let Ok(existing) = fs::read(&cache_path) {
                let _ = fs::remove_file(&temp_path);
                if existing.len() >= 44 {
                    return Ok(existing);
                }
            }
            let bytes = fs::read(&temp_path)?;
            let _ = fs::remove_file(&temp_path);
            return Ok(bytes);
        }

        Ok(fs::read(&cache_path)?)
    }

    pub fn recent_export_gallery_items(&self) -> Result<Vec<GalleryItem>, VideoServiceError> {
        let rows = {
            let db = self.db()?;
            let exists = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='video_export_jobs')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
            if !exists {
                return Ok(Vec::new());
            }
            let mut statement = db.prepare(
                "SELECT id,receipt_json FROM video_export_jobs WHERE state='succeeded' ORDER BY updated_at DESC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut items = Vec::new();
        for (stored_job_id, encoded) in rows {
            let (Ok(job_id), Ok(receipt)) = (
                Uuid::parse_str(&stored_job_id),
                serde_json::from_str::<JobReceipt>(&encoded),
            ) else {
                continue;
            };
            if receipt.job_id != job_id || receipt.state != JobState::Succeeded {
                continue;
            }
            for artifact in &receipt.artifacts {
                let Ok(asset_id) = Uuid::parse_str(&artifact.asset_id) else {
                    continue;
                };
                if !matches!(artifact.media_type.as_str(), "video/mp4" | "video/webm") {
                    continue;
                }
                let Some((path, media_type)) =
                    self.registered_export_path(job_id, &receipt, asset_id)?
                else {
                    continue;
                };
                let available = File::open(path)
                    .and_then(|file| file.metadata())
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0);
                if !available {
                    continue;
                }
                items.push(GalleryItem {
                    job_id,
                    asset_id,
                    media_type,
                    created_at: receipt.updated_at.clone(),
                    width: artifact.width.unwrap_or(0),
                    height: artifact.height.unwrap_or(0),
                    prompt: None,
                    model: None,
                    favorite: false,
                });
            }
        }
        Ok(items)
    }

    pub fn video_thumbnail_for_job(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<GalleryThumbnail>, VideoServiceError> {
        let row = {
            let db = self.db()?;
            db.query_row(
                "SELECT state,receipt_json FROM video_export_jobs WHERE id=?1",
                [job_id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        };
        let Some((stored_state, encoded)) = row else {
            return Ok(None);
        };
        if stored_state != "succeeded" {
            return Ok(None);
        }
        let receipt: JobReceipt = serde_json::from_str(&encoded)?;
        if receipt.job_id != job_id || receipt.state != JobState::Succeeded {
            return Ok(None);
        }
        let Some(artifact) = receipt.artifacts.iter().find(|artifact| {
            Uuid::parse_str(&artifact.asset_id).ok() == Some(asset_id)
                && matches!(artifact.media_type.as_str(), "video/mp4" | "video/webm")
        }) else {
            return Ok(None);
        };
        let Some((source_path, media_type)) =
            self.registered_export_path(job_id, &receipt, asset_id)?
        else {
            return Ok(None);
        };
        if media_type != artifact.media_type || File::open(&source_path).is_err() {
            return Err(VideoServiceError::AssetNotFound);
        }

        let _guard = self
            .thumbnail_lock
            .lock()
            .map_err(|_| VideoServiceError::Lock)?;
        let cache_path = self
            .data_dir
            .join("gallery-thumbnails")
            .join("video")
            .join(format!("{job_id}-{asset_id}.jpg"));
        if let Some(bytes) = read_thumbnail_cache(&cache_path)? {
            if valid_video_thumbnail(&bytes) {
                return Ok(Some(GalleryThumbnail {
                    media_type: "image/jpeg",
                    bytes,
                }));
            }
            let _ = fs::remove_file(&cache_path);
        }

        let source_len = fs::metadata(&source_path)?.len();
        if source_len == 0 || source_len > MAX_VIDEO_THUMBNAIL_INPUT_BYTES {
            return Err(VideoServiceError::InvalidMedia);
        }
        let mut args: Vec<OsString> = [
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-threads",
            "0",
            "-protocol_whitelist",
            "file,crypto,data",
            "-ss",
            "0",
            "-i",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(source_path.as_os_str().to_owned());
        args.extend([
            OsString::from("-map"),
            OsString::from("0:v:0"),
            OsString::from("-frames:v"),
            OsString::from("1"),
            OsString::from("-an"),
            OsString::from("-vf"),
            OsString::from(format!(
                "scale={VIDEO_THUMBNAIL_EDGE}:{VIDEO_THUMBNAIL_EDGE}:force_original_aspect_ratio=decrease"
            )),
            OsString::from("-q:v"),
            OsString::from("7"),
            OsString::from("-f"),
            OsString::from("image2pipe"),
            OsString::from("-vcodec"),
            OsString::from("mjpeg"),
            OsString::from("pipe:1"),
        ]);
        let output = run_tool(&self.ffmpeg_path(), &args, VIDEO_THUMBNAIL_TIMEOUT_MS)?;
        if output.stdout.is_empty()
            || output.stdout.len() > MAX_THUMBNAIL_BYTES
            || !valid_video_thumbnail(&output.stdout)
        {
            return Err(VideoServiceError::EmptyOutput);
        }
        if let Err(error) = write_thumbnail_cache(&cache_path, &output.stdout) {
            if let Some(bytes) = read_thumbnail_cache(&cache_path)? {
                if valid_video_thumbnail(&bytes) {
                    return Ok(Some(GalleryThumbnail {
                        media_type: "image/jpeg",
                        bytes,
                    }));
                }
            }
            return Err(VideoServiceError::Io(error));
        }
        Ok(Some(GalleryThumbnail {
            media_type: "image/jpeg",
            bytes: output.stdout,
        }))
    }

    fn write_media_stream<R: Read>(
        &self,
        file_name: &str,
        extension: &str,
        media_type: &str,
        duration_ms: Option<u64>,
        reader: R,
    ) -> Result<(String, u64), VideoServiceError> {
        let id = Uuid::new_v4().to_string();
        let stored_name = format!("{id}.{extension}");
        let temp_name = format!("{id}.part.{extension}");
        let temp_path = self.media_dir.join(&temp_name);
        let final_path = self.media_dir.join(&stored_name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        let mut limited = reader.take(self.config.max_media_bytes.saturating_add(1));
        let byte_len = match io::copy(&mut limited, &mut file) {
            Ok(length) => length,
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                return Err(error.into());
            }
        };
        if byte_len == 0 || byte_len > self.config.max_media_bytes {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(VideoServiceError::InvalidRequest(if byte_len == 0 {
                "media upload is empty".into()
            } else {
                "media upload exceeds the configured byte limit".into()
            }));
        }
        if let Err(error) = file.sync_all() {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(error.into());
        }
        drop(file);
        if let Err(error) = fs::rename(&temp_path, &final_path) {
            let _ = fs::remove_file(&temp_path);
            return Err(error.into());
        }
        let duration_param = duration_ms.map(|v| v as i64);
        let insert = self.db()?.execute(
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'media',?8)",
            params![
                id,
                stored_name,
                file_name,
                extension,
                media_type,
                byte_len as i64,
                duration_param,
                Utc::now().to_rfc3339()
            ],
        );
        if let Err(error) = insert {
            let _ = fs::remove_file(&final_path);
            return Err(error.into());
        }
        Ok((id, byte_len))
    }

    fn extract_video_frame_jpeg(
        &self,
        source_path: &Path,
        offset_ms: u64,
        edge: u32,
    ) -> Result<Vec<u8>, VideoServiceError> {
        let seek_sec = format!("{:.3}", offset_ms as f64 / 1000.0);
        let run_once = |seek_args: &[&str]| -> Result<Vec<u8>, VideoServiceError> {
            let mut args: Vec<OsString> = vec![
                OsString::from("-hide_banner"),
                OsString::from("-nostdin"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-threads"),
                OsString::from("0"),
                OsString::from("-protocol_whitelist"),
                OsString::from("file,crypto,data"),
            ];
            for item in seek_args {
                args.push(OsString::from(item));
            }
            args.push(OsString::from("-i"));
            args.push(source_path.as_os_str().to_owned());
            args.extend([
                OsString::from("-map"),
                OsString::from("0:v:0"),
                OsString::from("-frames:v"),
                OsString::from("1"),
                OsString::from("-an"),
                OsString::from("-vf"),
                OsString::from(format!(
                    "scale={edge}:{edge}:force_original_aspect_ratio=decrease"
                )),
                OsString::from("-q:v"),
                OsString::from("5"),
                OsString::from("-f"),
                OsString::from("image2pipe"),
                OsString::from("-vcodec"),
                OsString::from("mjpeg"),
                OsString::from("pipe:1"),
            ]);
            let output = run_tool(&self.ffmpeg_path(), &args, VIDEO_THUMBNAIL_TIMEOUT_MS)?;
            Ok(output.stdout)
        };

        let first = run_once(&["-noaccurate_seek", "-ss", &seek_sec])?;
        if !first.is_empty() && first.len() <= MAX_PREVIEW_FRAME_BYTES {
            return Ok(first);
        }
        // Fallback if seek landed past the last keyframe / duration rounding edge.
        let fallback = run_once(&["-ss", "0"])?;
        if fallback.is_empty() || fallback.len() > MAX_PREVIEW_FRAME_BYTES {
            return Err(VideoServiceError::EmptyOutput);
        }
        Ok(fallback)
    }

    fn extract_clip_mjpeg_frames(
        &self,
        source_path: &Path,
        clip: &VideoClip,
        sample_fps: f64,
        edge: u32,
        max_clip_frames: usize,
    ) -> Result<Vec<Vec<u8>>, VideoServiceError> {
        let start_sec = format!("{:.3}", clip.in_ms as f64 / 1000.0);
        let raw_dur_ms = clip.out_ms.saturating_sub(clip.in_ms).max(1);
        let dur_sec = format!("{:.3}", raw_dur_ms as f64 / 1000.0);
        let speed = if clip.speed.is_finite() && clip.speed > 0.0 {
            clip.speed.clamp(0.25, 4.0)
        } else {
            1.0
        };
        let vf = format!(
            "setpts=(PTS-STARTPTS)/{speed:.4},fps={sample_fps:.4},scale={edge}:{edge}:force_original_aspect_ratio=decrease"
        );
        let frame_limit = max_clip_frames.max(1);
        let args: Vec<OsString> = vec![
            OsString::from("-hide_banner"),
            OsString::from("-nostdin"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-threads"),
            OsString::from("0"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file,crypto,data"),
            OsString::from("-ss"),
            OsString::from(start_sec),
            OsString::from("-t"),
            OsString::from(dur_sec),
            OsString::from("-i"),
            source_path.as_os_str().to_owned(),
            OsString::from("-map"),
            OsString::from("0:v:0"),
            OsString::from("-an"),
            OsString::from("-sn"),
            OsString::from("-dn"),
            OsString::from("-vf"),
            OsString::from(vf),
            OsString::from("-frames:v"),
            OsString::from(frame_limit.to_string()),
            OsString::from("-f"),
            OsString::from("image2pipe"),
            OsString::from("-vcodec"),
            OsString::from("mjpeg"),
            OsString::from("-q:v"),
            OsString::from("7"),
            OsString::from("pipe:1"),
        ];
        let timeout_ms = self
            .config
            .command_timeout_ms
            .min(PREVIEW_STRIP_CLIP_TIMEOUT_MS);
        let output = run_tool_with_limit(
            &self.ffmpeg_path(),
            &args,
            timeout_ms,
            MAX_PREVIEW_STRIP_PIPE_BYTES,
        )?;
        let mut parsed: Vec<Vec<u8>> = split_mjpeg_frames(&output.stdout)
            .into_iter()
            .take(frame_limit)
            .map(|frame| frame.to_vec())
            .collect();
        if parsed.is_empty() {
            if let Ok(single) = self.extract_video_frame_jpeg(source_path, clip.in_ms, edge) {
                parsed.push(single);
            }
        }
        Ok(parsed)
    }

    fn registered_export_path(
        &self,
        job_id: Uuid,
        receipt: &JobReceipt,
        asset_id: Uuid,
    ) -> Result<Option<(PathBuf, String)>, VideoServiceError> {
        if receipt.job_id != job_id
            || receipt.state != JobState::Succeeded
            || !receipt.artifacts.iter().any(|item| {
                Uuid::parse_str(&item.asset_id).ok() == Some(asset_id)
                    && matches!(item.media_type.as_str(), "video/mp4" | "video/webm")
            })
        {
            return Ok(None);
        }
        let record = {
            let db = self.db()?;
            load_asset(&db, &asset_id.to_string())?
        };
        let Some(record) = record.filter(|item| item.kind == "export") else {
            return Ok(None);
        };
        if !matches!(record.media_type.as_str(), "video/mp4" | "video/webm")
            || !receipt.artifacts.iter().any(|item| {
                Uuid::parse_str(&item.asset_id).ok() == Some(asset_id)
                    && item.media_type == record.media_type
            })
        {
            return Ok(None);
        }
        match self.asset_path(&record) {
            Ok(path) => Ok(Some((path, record.media_type))),
            Err(VideoServiceError::AssetNotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>, VideoServiceError> {
        self.db.lock().map_err(|_| VideoServiceError::Lock)
    }

    fn history(&self) -> Result<MutexGuard<'_, HashMap<String, ProjectHistory>>, VideoServiceError> {
        self.history.lock().map_err(|_| VideoServiceError::Lock)
    }

    fn attach_history_meta(&self, project: &mut VideoProject) -> Result<(), VideoServiceError> {
        let history = self.history()?;
        let (undo_count, redo_count) = history
            .get(&project.id)
            .map(ProjectHistory::counts)
            .unwrap_or((0, 0));
        apply_history_counts(project, undo_count, redo_count);
        Ok(())
    }

    fn record_undo_snapshot(
        &self,
        project: &mut VideoProject,
        before: ProjectSnapshot,
    ) -> Result<(), VideoServiceError> {
        let mut history = self.history()?;
        let entry = history.entry(project.id.clone()).or_default();
        entry.push_undo(before);
        let (undo_count, redo_count) = entry.counts();
        apply_history_counts(project, undo_count, redo_count);
        Ok(())
    }

    fn invalidate_preview_cache(&self, project_id: &str) {
        if let Ok(mut cache) = self.preview_strip_cache.lock() {
            cache.invalidate_project(project_id);
        }
    }

    #[allow(dead_code)]
    fn save_project(&self, project: &mut VideoProject) -> Result<(), VideoServiceError> {
        let db = self.db()?;
        save_project(&db, project)
    }

    pub fn media_info(&self, media_id: &str) -> Result<VideoMediaRef, VideoServiceError> {
        let media = self.media_record(media_id)?;
        Ok(VideoMediaRef {
            media_id: media.id,
            file_name: media.file_name,
            media_type: media.media_type,
            bytes: media.byte_len,
            duration_ms: media.duration_ms,
            width: None,
            height: None,
        })
    }

    fn media_record(&self, media_id: &str) -> Result<MediaRecord, VideoServiceError> {
        Uuid::parse_str(media_id).map_err(|_| VideoServiceError::MediaNotFound)?;
        let db = self.db()?;
        load_asset(&db, media_id)?
            .filter(|record| record.kind == "media")
            .ok_or(VideoServiceError::MediaNotFound)
    }

    fn asset_path(&self, record: &MediaRecord) -> Result<PathBuf, VideoServiceError> {
        let asset_root = match record.kind.as_str() {
            "media" => &self.media_dir,
            "export" => &self.export_dir,
            _ => return Err(VideoServiceError::AssetNotFound),
        };
        let expected_name = format!("{}.{}", record.id, record.extension);
        if record.stored_name != expected_name || !is_supported_asset_extension(&record.extension) {
            return Err(VideoServiceError::AssetNotFound);
        }
        let candidate = asset_root.join(&record.stored_name);
        let metadata =
            fs::symlink_metadata(&candidate).map_err(|_| VideoServiceError::AssetNotFound)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(VideoServiceError::AssetNotFound);
        }
        let canonical = candidate
            .canonicalize()
            .map_err(|_| VideoServiceError::AssetNotFound)?;
        if !canonical.starts_with(asset_root) {
            return Err(VideoServiceError::AssetNotFound);
        }
        Ok(canonical)
    }

    fn probe_media(&self, path: &Path) -> Result<MediaProbe, VideoServiceError> {
        let args = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file,crypto,data"),
            OsString::from("-show_entries"),
            OsString::from("format=duration:stream=codec_type,width,height"),
            OsString::from("-of"),
            OsString::from("json"),
            OsString::from("-i"),
            path.as_os_str().to_owned(),
        ];
        let output = run_tool(&self.ffprobe_path(), &args, self.config.command_timeout_ms)?;
        let value: Value =
            serde_json::from_slice(&output.stdout).map_err(|_| VideoServiceError::InvalidMedia)?;
        parse_probe(&value)
    }

    fn probe_audio(&self, path: &Path) -> Result<u64, VideoServiceError> {
        let args = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file,crypto,data"),
            OsString::from("-show_entries"),
            OsString::from("format=duration:stream=codec_type"),
            OsString::from("-of"),
            OsString::from("json"),
            OsString::from("-i"),
            path.as_os_str().to_owned(),
        ];
        let output = run_tool(&self.ffprobe_path(), &args, self.config.command_timeout_ms)?;
        let value: Value =
            serde_json::from_slice(&output.stdout).map_err(|_| VideoServiceError::InvalidMedia)?;
        parse_audio_probe(&value)
    }

    fn ffmpeg_path(&self) -> PathBuf {
        self.config
            .ffmpeg_program
            .clone()
            .unwrap_or_else(|| PathBuf::from("ffmpeg"))
    }

    fn ffprobe_path(&self) -> PathBuf {
        if let Some(path) = &self.config.ffprobe_program {
            return path.clone();
        }
        if let Some(ffmpeg) = &self.config.ffmpeg_program {
            let stem = ffmpeg
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            if stem.eq_ignore_ascii_case("ffmpeg") {
                let extension = ffmpeg.extension();
                let mut name = OsString::from("ffprobe");
                if let Some(extension) = extension {
                    name.push(".");
                    name.push(extension);
                }
                return ffmpeg.with_file_name(name);
            }
        }
        PathBuf::from("ffprobe")
    }

    fn render_project(
        &self,
        project_id: &str,
        format: VideoExportFormat,
        job_id: Option<Uuid>,
    ) -> Result<ArtifactRef, VideoServiceError> {
        let project = self.get_project(project_id)?;
        if project.clips.is_empty() {
            return Err(VideoServiceError::InvalidRequest(
                "project has no clips to export".into(),
            ));
        }

        let mut sources = Vec::with_capacity(project.clips.len());
        let mut has_image_clip = false;
        for clip in &project.clips {
            validate_clip(clip)?;
            let media = self.media_record(&clip.media_id)?;
            let path = self.asset_path(&media)?;
            let is_image = clip.is_image() || is_image_extension(&media.extension);
            if is_image {
                has_image_clip = true;
                let (w, h) = read_image_dimensions(&path)?;
                let mut normalized_clip = clip.clone();
                normalized_clip.kind = "image".to_owned();
                let probe = MediaProbe {
                    duration_ms: normalized_clip.source_duration_ms,
                    width: w,
                    height: h,
                    has_audio: false,
                };
                sources.push((normalized_clip, path, probe));
            } else {
                let probe = self.probe_media(&path)?;
                if clip.out_ms > probe.duration_ms.saturating_add(1000) {
                    return Err(VideoServiceError::InvalidRequest(
                        "clip trim exceeds source duration".into(),
                    ));
                }
                sources.push((clip.clone(), path, probe));
            }
        }

        let mut audio_sources = Vec::with_capacity(project.audio_clips.len());
        for audio in &project.audio_clips {
            validate_audio_clip(audio)?;
            let media = self.media_record(&audio.media_id)?;
            let path = self.asset_path(&media)?;
            audio_sources.push((audio.clone(), path));
        }

        let mut pip_sources = Vec::with_capacity(project.pip_clips.len());
        for pip in &project.pip_clips {
            validate_pip_clip(pip)?;
            let media = self.media_record(&pip.media_id)?;
            if !is_image_extension(&media.extension) {
                return Err(VideoServiceError::InvalidRequest(
                    "PiP media asset must be a supported image".into(),
                ));
            }
            let path = self.asset_path(&media)?;
            let _ = read_image_dimensions(&path)?;
            pip_sources.push((pip.clone(), path));
        }

        // Preserve legacy single-track resolution behavior when project uses default canvas
        // without overlays, PiP clips, image clips, or BGM tracks; otherwise honor project.canvas.
        let use_project_canvas = project.canvas != VideoCanvasSpec::default()
            || has_image_clip
            || !pip_sources.is_empty()
            || !project.overlays.is_empty()
            || !audio_sources.is_empty();
        let (width, height, fps) = if use_project_canvas {
            validate_canvas_spec(&project.canvas)?;
            (project.canvas.width, project.canvas.height, project.canvas.fps)
        } else {
            let (w, h) = output_dimensions(sources[0].2.width, sources[0].2.height)?;
            (w, h, project.canvas.fps.clamp(10, 60))
        };

        // Materialize overlay texts into controlled UTF-8 files (never interpolate user text into filter expressions).
        let asset_id = Uuid::new_v4();
        let overlay_tmp_dir = self.export_dir.join(format!(".overlays-{asset_id}"));
        let _overlay_guard = if project.overlays.is_empty() {
            None
        } else {
            fs::create_dir_all(&overlay_tmp_dir)?;
            Some(TempDirGuard(overlay_tmp_dir.clone()))
        };

        let mut overlay_specs = Vec::with_capacity(project.overlays.len());
        for (idx, overlay) in project.overlays.iter().enumerate() {
            validate_overlay(overlay)?;
            let text_file = overlay_tmp_dir.join(format!("overlay_{idx}.txt"));
            fs::write(&text_file, overlay.text.as_bytes())?;
            overlay_specs.push(OverlayRenderSpec {
                overlay: overlay.clone(),
                text_file,
            });
        }

        let font_path = if overlay_specs.is_empty() {
            None
        } else {
            resolve_cjk_font_path()
        };

        let filter = build_multitrack_filter_graph_with_pips(
            &sources,
            &pip_sources,
            &overlay_specs,
            &audio_sources,
            width,
            height,
            fps,
            font_path.as_deref(),
        );
        let total_duration_ms = estimate_timeline_duration_ms(&sources, fps);

        let temporary = self
            .export_dir
            .join(format!("{asset_id}.part.{}", format.extension()));
        let final_name = format!("{asset_id}.{}", format.extension());
        let final_path = self.export_dir.join(&final_name);

        let build_export_args = |mp4_encoder: Option<&str>| -> Vec<OsString> {
            let mut args = vec![
                OsString::from("-hide_banner"),
                OsString::from("-nostdin"),
                OsString::from("-y"),
                OsString::from("-v"),
                OsString::from("error"),
                OsString::from("-nostats"),
                OsString::from("-threads"),
                OsString::from("0"),
                OsString::from("-progress"),
                OsString::from("pipe:1"),
            ];

            for (clip, path, _) in &sources {
                args.push(OsString::from("-protocol_whitelist"));
                args.push(OsString::from("file,crypto,data"));
                if clip.is_image() && !clip_uses_zoompan(clip) {
                    let dur_sec = clip_effective_duration_ms_f64(clip) / 1000.0;
                    args.push(OsString::from("-loop"));
                    args.push(OsString::from("1"));
                    args.push(OsString::from("-framerate"));
                    args.push(OsString::from(fps.to_string()));
                    args.push(OsString::from("-t"));
                    args.push(OsString::from(format!("{dur_sec:.3}")));
                }
                args.push(OsString::from("-i"));
                args.push(path.as_os_str().to_owned());
            }

            for (_, path) in &audio_sources {
                args.push(OsString::from("-protocol_whitelist"));
                args.push(OsString::from("file,crypto,data"));
                args.push(OsString::from("-i"));
                args.push(path.as_os_str().to_owned());
            }

            for (pip, path) in &pip_sources {
                args.push(OsString::from("-protocol_whitelist"));
                args.push(OsString::from("file,crypto,data"));
                let pip_end_sec =
                    (pip.start_ms.saturating_add(pip.duration_ms) as f64 / 1000.0).max(0.05);
                args.push(OsString::from("-loop"));
                args.push(OsString::from("1"));
                args.push(OsString::from("-framerate"));
                args.push(OsString::from(fps.to_string()));
                args.push(OsString::from("-t"));
                args.push(OsString::from(format!("{pip_end_sec:.3}")));
                args.push(OsString::from("-i"));
                args.push(path.as_os_str().to_owned());
            }

            args.extend([
                OsString::from("-filter_complex"),
                OsString::from(filter.clone()),
                OsString::from("-map"),
                OsString::from("[vout]"),
                OsString::from("-map"),
                OsString::from("[aout]"),
                OsString::from("-r"),
                OsString::from(fps.to_string()),
            ]);

            match format {
                VideoExportFormat::Mp4 => {
                    let encoder = mp4_encoder.unwrap_or("libx264");
                    args.extend(video_hw::h264_encode_args(encoder));
                    args.extend([
                        OsString::from("-c:a"),
                        OsString::from("aac"),
                        OsString::from("-b:a"),
                        OsString::from("192k"),
                        OsString::from("-movflags"),
                        OsString::from("+faststart"),
                        OsString::from("-f"),
                        OsString::from("mp4"),
                    ]);
                }
                VideoExportFormat::Webm => args.extend([
                    OsString::from("-c:v"),
                    OsString::from("libvpx-vp9"),
                    OsString::from("-deadline"),
                    OsString::from("good"),
                    OsString::from("-cpu-used"),
                    OsString::from("2"),
                    OsString::from("-crf"),
                    OsString::from("32"),
                    OsString::from("-b:v"),
                    OsString::from("0"),
                    OsString::from("-c:a"),
                    OsString::from("libopus"),
                    OsString::from("-b:a"),
                    OsString::from("128k"),
                    OsString::from("-f"),
                    OsString::from("webm"),
                ]),
            }
            args.push(temporary.as_os_str().to_owned());
            args
        };

        let primary_encoder = if format == VideoExportFormat::Mp4 {
            Some(self.hardware_info().active_encoder)
        } else {
            None
        };
        let used_hw_encoder = primary_encoder
            .as_deref()
            .is_some_and(|enc| enc != "libx264");

        let run_export = |args: &[OsString]| -> Result<(), VideoServiceError> {
            let mut last_pct: u8 = 5;
            run_ffmpeg_with_progress(
                &self.ffmpeg_path(),
                args,
                self.config.command_timeout_ms,
                total_duration_ms,
                |pct| {
                    if pct >= last_pct.saturating_add(5) {
                        last_pct = pct;
                        if let Some(id) = job_id {
                            let _ = self.update_export_progress(id, pct);
                        }
                    }
                },
            )
        };

        let primary_args = build_export_args(primary_encoder.as_deref());
        let primary_result = run_export(&primary_args);
        let should_fallback_to_sw = match &primary_result {
            Err(VideoServiceError::ToolFailed(_)) if used_hw_encoder => true,
            Ok(()) if used_hw_encoder => !fs::metadata(&temporary)
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0),
            _ => false,
        };

        if should_fallback_to_sw {
            let _ = fs::remove_file(&temporary);
            let fallback_args = build_export_args(Some("libx264"));
            if let Err(error) = run_export(&fallback_args) {
                let _ = fs::remove_file(&temporary);
                return Err(error);
            }
        } else if let Err(error) = primary_result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }

        let metadata = match fs::metadata(&temporary) {
            Ok(value) if value.is_file() && value.len() > 0 => value,
            _ => {
                let _ = fs::remove_file(&temporary);
                return Err(VideoServiceError::EmptyOutput);
            }
        };
        if let Err(error) = fs::rename(&temporary, &final_path) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
        let now = Utc::now().to_rfc3339();
        let insert = self.db()?.execute(
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'export',?8)",
            params![
                asset_id.to_string(),
                final_name,
                format!("export.{}", format.extension()),
                format.extension(),
                format.media_type(),
                metadata.len() as i64,
                total_duration_ms as i64,
                now
            ],
        );
        if let Err(error) = insert {
            let _ = fs::remove_file(&final_path);
            return Err(error.into());
        }
        Ok(ArtifactRef {
            asset_id: asset_id.to_string(),
            media_type: format.media_type().to_owned(),
            bytes: metadata.len(),
            width: Some(width),
            height: Some(height),
            // 视频不走「生成后写工作区」那条链路（那是图片的概念），这里恒为空。
            saved_to: None,
            save_error: None,
        })
    }

    fn claim_export_job(
        &self,
        job_id: Uuid,
    ) -> Result<Option<(String, String, JobReceipt)>, VideoServiceError> {
        let db = self.db()?;
        let row = db
            .query_row(
                "SELECT project_id,format,receipt_json FROM video_export_jobs WHERE id=?1",
                [job_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or(VideoServiceError::ExportJobNotFound)?;
        let mut receipt: JobReceipt = serde_json::from_str(&row.2)?;
        if receipt.state != JobState::Queued {
            return Ok(None);
        }
        receipt.state = JobState::Running;
        receipt.progress_percent = Some(5);
        receipt.updated_at = Utc::now().to_rfc3339();
        let changed = db.execute(
            "UPDATE video_export_jobs SET state='running',receipt_json=?2,updated_at=?3,progress_percent=5 WHERE id=?1 AND state='queued'",
            params![
                job_id.to_string(),
                serde_json::to_string(&receipt)?,
                receipt.updated_at
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some((row.0, row.1, receipt)))
    }

    fn update_export_progress(
        &self,
        job_id: Uuid,
        progress_percent: u8,
    ) -> Result<(), VideoServiceError> {
        let clamped = progress_percent.min(99);
        let db = self.db()?;
        let encoded = db
            .query_row(
                "SELECT receipt_json FROM video_export_jobs WHERE id=?1 AND state='running'",
                [job_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(encoded) = encoded else {
            return Ok(());
        };
        let mut receipt: JobReceipt = serde_json::from_str(&encoded)?;
        receipt.progress_percent = Some(clamped);
        receipt.updated_at = Utc::now().to_rfc3339();
        db.execute(
            "UPDATE video_export_jobs SET receipt_json=?2,updated_at=?3,progress_percent=?4 WHERE id=?1 AND state='running'",
            params![
                job_id.to_string(),
                serde_json::to_string(&receipt)?,
                receipt.updated_at,
                clamped as i64
            ],
        )?;
        Ok(())
    }

    fn save_export_receipt(
        &self,
        job_id: Uuid,
        receipt: &JobReceipt,
    ) -> Result<(), VideoServiceError> {
        let db = self.db()?;
        let pct = receipt.progress_percent.unwrap_or(0) as i64;
        db.execute(
            "UPDATE video_export_jobs SET state=?2,receipt_json=?3,updated_at=?4,progress_percent=?5 WHERE id=?1",
            params![
                job_id.to_string(),
                receipt.state.as_str(),
                serde_json::to_string(receipt)?,
                receipt.updated_at,
                pct
            ],
        )?;
        Ok(())
    }
}

fn ensure_export_progress_column(db: &Connection) -> Result<(), VideoServiceError> {
    let mut stmt = db.prepare("PRAGMA table_info(video_export_jobs)")?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !cols.iter().any(|c| c == "progress_percent") {
        db.execute(
            "ALTER TABLE video_export_jobs ADD COLUMN progress_percent INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

fn validate_project_name(name: &str) -> Result<&str, VideoServiceError> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 200 {
        return Err(VideoServiceError::InvalidRequest(
            "project name must be 1 to 200 non-control characters".into(),
        ));
    }
    Ok(name)
}

fn clean_basename(filename: &str) -> Result<String, VideoServiceError> {
    let base = filename
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or_default()
        .trim();
    if base.is_empty() || base.chars().count() > 200 || base.chars().any(char::is_control) {
        return Err(VideoServiceError::InvalidRequest(
            "media filename is invalid".into(),
        ));
    }
    Ok(base.to_owned())
}

fn resolve_named_file(source_path: &Path, name: &str) -> String {
    let trimmed = name.trim();
    let source_name = source_path
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    if trimmed.is_empty() {
        return source_name.to_owned();
    }
    if trimmed.contains('.') {
        return trimmed.to_owned();
    }
    if let Some(ext) = source_path.extension().and_then(|v| v.to_str()) {
        format!("{trimmed}.{ext}")
    } else {
        trimmed.to_owned()
    }
}

fn validate_video_filename(filename: &str) -> Result<(String, String, String), VideoServiceError> {
    let base = clean_basename(filename)?;
    let extension = base
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| is_video_extension(ext))
        .ok_or_else(|| {
            VideoServiceError::InvalidRequest(
                "supported video extensions are mp4, mov, mkv, webm, avi, and m4v".into(),
            )
        })?;
    let media_type = match extension.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        _ => unreachable!(),
    };
    Ok((base, extension, media_type.to_owned()))
}

fn validate_image_filename(filename: &str) -> Result<(String, String, String), VideoServiceError> {
    let base = clean_basename(filename)?;
    let extension = base
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| is_image_extension(ext))
        .ok_or_else(|| {
            VideoServiceError::InvalidRequest(
                "supported image extensions are png, jpg, jpeg, and webp".into(),
            )
        })?;
    let media_type = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => unreachable!(),
    };
    Ok((base, extension, media_type.to_owned()))
}

fn validate_audio_filename(filename: &str) -> Result<(String, String, String), VideoServiceError> {
    let base = clean_basename(filename)?;
    let extension = base
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| is_audio_extension(ext))
        .ok_or_else(|| {
            VideoServiceError::InvalidRequest(
                "supported audio extensions are mp3, wav, aac, m4a, ogg, and flac".into(),
            )
        })?;
    let media_type = match extension.as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        _ => unreachable!(),
    };
    Ok((base, extension, media_type.to_owned()))
}

fn validate_media_filename(filename: &str) -> Result<(String, String, String), VideoServiceError> {
    let base = clean_basename(filename)?;
    let ext = base
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if is_video_extension(&ext) {
        validate_video_filename(&base)
    } else if is_image_extension(&ext) {
        validate_image_filename(&base)
    } else if is_audio_extension(&ext) {
        validate_audio_filename(&base)
    } else {
        Err(VideoServiceError::InvalidRequest(
            "supported media extensions are mp4, mov, mkv, webm, avi, m4v, png, jpg, jpeg, webp, mp3, wav, aac, m4a, ogg, and flac".into(),
        ))
    }
}

fn is_video_extension(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v"
    )
}

fn is_image_extension(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp"
    )
}

fn is_audio_extension(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "mp3" | "wav" | "aac" | "m4a" | "ogg" | "flac"
    )
}

fn is_supported_asset_extension(extension: &str) -> bool {
    is_video_extension(extension) || is_image_extension(extension) || is_audio_extension(extension)
}

fn read_image_dimensions(path: &Path) -> Result<(u32, u32), VideoServiceError> {
    let reader = image::ImageReader::open(path)
        .map_err(|_| VideoServiceError::InvalidMedia)?
        .with_guessed_format()
        .map_err(|_| VideoServiceError::InvalidMedia)?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|_| VideoServiceError::InvalidMedia)?;
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(VideoServiceError::InvalidMedia);
    }
    Ok((w, h))
}

fn render_image_preview_jpeg(path: &Path, edge: u32) -> Result<Vec<u8>, VideoServiceError> {
    let mut reader = image::ImageReader::open(path)
        .map_err(|_| VideoServiceError::InvalidMedia)?
        .with_guessed_format()
        .map_err(|_| VideoServiceError::InvalidMedia)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| VideoServiceError::InvalidMedia)?;
    let (w, h) = decoded.dimensions();
    if w == 0 || h == 0 {
        return Err(VideoServiceError::InvalidMedia);
    }
    let scaled = decoded.thumbnail(edge, edge);
    let rgb = image::DynamicImage::ImageRgb8(scaled.to_rgb8());
    let mut out = Cursor::new(Vec::new());
    rgb.write_to(&mut out, image::ImageFormat::Jpeg)
        .map_err(|_| VideoServiceError::InvalidMedia)?;
    let bytes = out.into_inner();
    if bytes.is_empty() || bytes.len() > MAX_PREVIEW_FRAME_BYTES {
        return Err(VideoServiceError::EmptyOutput);
    }
    Ok(bytes)
}

fn read_bounded_cache(path: &Path, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(value)
            if !value.file_type().is_symlink()
                && value.is_file()
                && value.len() > 0
                && value.len() <= max_bytes as u64 =>
        {
            value
        }
        Ok(_) => return Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((max_bytes + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn write_bounded_cache(path: &Path, bytes: &[u8], max_bytes: usize) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Ok(());
    }
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".cache-{}.tmp", Uuid::new_v4()));
    let res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&temp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    res
}

fn decode_project(
    id: &str,
    name: &str,
    encoded: &str,
    updated_at: &str,
) -> Result<VideoProject, VideoServiceError> {
    let document: ProjectDocument = serde_json::from_str(encoded)?;
    if document.version != 1 || !document.zoom.is_finite() || document.clips.len() > MAX_CLIPS {
        return Err(VideoServiceError::InvalidRequest(
            "stored project schema is invalid".into(),
        ));
    }
    let project = VideoProject {
        id: id.to_owned(),
        name: name.to_owned(),
        zoom: document.zoom,
        clips: document.clips,
        pip_clips: document.pip_clips,
        overlays: document.overlays,
        audio_clips: document.audio_clips,
        canvas: document.canvas,
        updated_at: updated_at.to_owned(),
        can_undo: false,
        can_redo: false,
        undo_count: 0,
        redo_count: 0,
    };
    validate_project_state(&project)?;
    Ok(project)
}

fn load_project(db: &Connection, project_id: &str) -> Result<VideoProject, VideoServiceError> {
    Uuid::parse_str(project_id).map_err(|_| VideoServiceError::ProjectNotFound)?;
    let row = db
        .query_row(
            "SELECT id,title,project_json,updated_at FROM projects WHERE id=?1",
            [project_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or(VideoServiceError::ProjectNotFound)?;
    decode_project(&row.0, &row.1, &row.2, &row.3)
}

fn save_project(db: &Connection, project: &mut VideoProject) -> Result<(), VideoServiceError> {
    validate_project_state(project)?;
    project.updated_at = Utc::now().to_rfc3339();
    let document = ProjectDocument {
        version: 1,
        zoom: project.zoom,
        clips: project.clips.clone(),
        pip_clips: project.pip_clips.clone(),
        overlays: project.overlays.clone(),
        audio_clips: project.audio_clips.clone(),
        canvas: project.canvas.clone(),
    };
    let changed = db.execute(
        "UPDATE projects SET title=?2,project_json=?3,updated_at=?4 WHERE id=?1",
        params![
            project.id,
            project.name,
            serde_json::to_string(&document)?,
            project.updated_at
        ],
    )?;
    if changed == 0 {
        return Err(VideoServiceError::ProjectNotFound);
    }
    Ok(())
}

fn validate_project_state(project: &VideoProject) -> Result<(), VideoServiceError> {
    if !project.zoom.is_finite() || !(1.0..=500.0).contains(&project.zoom) {
        return Err(VideoServiceError::InvalidRequest(
            "zoom must be finite and between 1 and 500".into(),
        ));
    }
    if project.clips.len() > MAX_CLIPS {
        return Err(VideoServiceError::InvalidRequest(
            "project clip limit reached".into(),
        ));
    }
    if project.pip_clips.len() > MAX_PIP_CLIPS {
        return Err(VideoServiceError::InvalidRequest(
            "project PiP clip limit reached".into(),
        ));
    }
    if project.overlays.len() > MAX_OVERLAYS {
        return Err(VideoServiceError::InvalidRequest(
            "project overlay limit reached".into(),
        ));
    }
    if project.audio_clips.len() > MAX_AUDIO_CLIPS {
        return Err(VideoServiceError::InvalidRequest(
            "project audio clip limit reached".into(),
        ));
    }
    validate_canvas_spec(&project.canvas)?;

    let mut clip_ids = HashSet::new();
    for clip in &project.clips {
        validate_clip(clip)?;
        if !clip_ids.insert(clip.id.as_str()) {
            return Err(VideoServiceError::InvalidRequest(
                "clip ids must be unique".into(),
            ));
        }
    }

    let mut pip_ids = HashSet::new();
    for pip in &project.pip_clips {
        validate_pip_clip(pip)?;
        if !pip_ids.insert(pip.id.as_str()) {
            return Err(VideoServiceError::InvalidRequest(
                "PiP clip ids must be unique".into(),
            ));
        }
    }

    let mut overlay_ids = HashSet::new();
    for overlay in &project.overlays {
        validate_overlay(overlay)?;
        if !overlay_ids.insert(overlay.id.as_str()) {
            return Err(VideoServiceError::InvalidRequest(
                "overlay ids must be unique".into(),
            ));
        }
    }

    let mut audio_ids = HashSet::new();
    for audio in &project.audio_clips {
        validate_audio_clip(audio)?;
        if !audio_ids.insert(audio.id.as_str()) {
            return Err(VideoServiceError::InvalidRequest(
                "audio clip ids must be unique".into(),
            ));
        }
    }
    Ok(())
}

fn validate_clip(clip: &VideoClip) -> Result<(), VideoServiceError> {
    Uuid::parse_str(&clip.id)
        .map_err(|_| VideoServiceError::InvalidRequest("clip id is invalid".into()))?;
    Uuid::parse_str(&clip.media_id)
        .map_err(|_| VideoServiceError::InvalidRequest("media id is invalid".into()))?;
    if clip.name.trim().is_empty()
        || clip.name.chars().any(char::is_control)
        || clip.name.chars().count() > 200
    {
        return Err(VideoServiceError::InvalidRequest(
            "clip name is invalid".into(),
        ));
    }
    if !matches!(clip.kind.as_str(), "video" | "image" | "html_anim") {
        return Err(VideoServiceError::InvalidRequest(
            "clip kind must be video, image, or html_anim".into(),
        ));
    }
    if clip.source_duration_ms == 0
        || clip.source_duration_ms > MAX_DURATION_MS
        || clip.in_ms >= clip.out_ms
        || clip.out_ms > clip.source_duration_ms
    {
        return Err(VideoServiceError::InvalidRequest(
            "clip trim must be within its source duration".into(),
        ));
    }
    if !clip.speed.is_finite() || !(0.25..=4.0).contains(&clip.speed) {
        return Err(VideoServiceError::InvalidRequest(
            "clip speed must be finite and between 0.25 and 4.0".into(),
        ));
    }
    if !clip.volume.is_finite() || !(0.0..=2.0).contains(&clip.volume) {
        return Err(VideoServiceError::InvalidRequest(
            "clip volume must be finite and between 0.0 and 2.0".into(),
        ));
    }
    if let Some(transition) = &clip.transition_in {
        validate_transition(transition)?;
    }
    Ok(())
}

fn validate_transition(transition: &VideoTransition) -> Result<(), VideoServiceError> {
    if transition.kind != VideoTransitionKind::None
        && !(50..=5000).contains(&transition.duration_ms)
    {
        return Err(VideoServiceError::InvalidRequest(
            "transition duration_ms must be between 50 and 5000".into(),
        ));
    }
    Ok(())
}

fn validate_canvas_spec(spec: &VideoCanvasSpec) -> Result<(), VideoServiceError> {
    if !(64..=MAX_DIMENSION).contains(&spec.width)
        || !(64..=MAX_DIMENSION).contains(&spec.height)
        || spec.width % 2 != 0
        || spec.height % 2 != 0
    {
        return Err(VideoServiceError::InvalidRequest(
            "canvas width and height must be even numbers between 64 and 3840".into(),
        ));
    }
    if !(10..=60).contains(&spec.fps) {
        return Err(VideoServiceError::InvalidRequest(
            "canvas fps must be between 10 and 60".into(),
        ));
    }
    Ok(())
}

fn validate_overlay(overlay: &VideoTextOverlay) -> Result<(), VideoServiceError> {
    if overlay.id.trim().is_empty()
        || overlay.id.len() > 128
        || overlay.id.chars().any(char::is_control)
    {
        return Err(VideoServiceError::InvalidRequest(
            "overlay id is invalid".into(),
        ));
    }
    if overlay.text.trim().is_empty()
        || overlay.text.chars().count() > 500
        || overlay
            .text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\r')
    {
        return Err(VideoServiceError::InvalidRequest(
            "overlay text must be 1 to 500 printable characters".into(),
        ));
    }
    if overlay.start_ms >= overlay.end_ms || overlay.end_ms > MAX_DURATION_MS {
        return Err(VideoServiceError::InvalidRequest(
            "overlay start_ms must be less than end_ms".into(),
        ));
    }
    if !overlay.x_ratio.is_finite()
        || !(0.0..=1.0).contains(&overlay.x_ratio)
        || !overlay.y_ratio.is_finite()
        || !(0.0..=1.0).contains(&overlay.y_ratio)
    {
        return Err(VideoServiceError::InvalidRequest(
            "overlay coordinates must be finite and within 0.0..=1.0".into(),
        ));
    }
    if !(12..=200).contains(&overlay.font_size) {
        return Err(VideoServiceError::InvalidRequest(
            "overlay font_size must be between 12 and 200".into(),
        ));
    }
    if parse_hex_color_ffmpeg(&overlay.color).is_none() {
        return Err(VideoServiceError::InvalidRequest(
            "overlay color must be a hex color like #RRGGBB or #RRGGBBAA".into(),
        ));
    }
    if let Some(bg) = &overlay.bg_color {
        if !bg.trim().is_empty() && parse_hex_color_ffmpeg(bg).is_none() {
            return Err(VideoServiceError::InvalidRequest(
                "overlay bg_color must be a hex color like #RRGGBB or #RRGGBBAA".into(),
            ));
        }
    }
    if !matches!(
        overlay.style.as_str(),
        "title" | "subtitle" | "badge" | "kinetic"
    ) {
        return Err(VideoServiceError::InvalidRequest(
            "overlay style must be title, subtitle, badge, or kinetic".into(),
        ));
    }
    Ok(())
}

fn validate_audio_clip(audio: &VideoAudioClip) -> Result<(), VideoServiceError> {
    if audio.id.trim().is_empty()
        || audio.id.len() > 128
        || audio.id.chars().any(char::is_control)
    {
        return Err(VideoServiceError::InvalidRequest(
            "audio clip id is invalid".into(),
        ));
    }
    Uuid::parse_str(&audio.media_id)
        .map_err(|_| VideoServiceError::InvalidRequest("audio media_id is invalid".into()))?;
    if audio.name.trim().is_empty()
        || audio.name.chars().any(char::is_control)
        || audio.name.chars().count() > 200
    {
        return Err(VideoServiceError::InvalidRequest(
            "audio clip name is invalid".into(),
        ));
    }
    if audio.source_duration_ms == 0
        || audio.source_duration_ms > MAX_DURATION_MS
        || audio.in_ms >= audio.out_ms
        || audio.out_ms > audio.source_duration_ms
        || audio.start_ms > MAX_DURATION_MS
    {
        return Err(VideoServiceError::InvalidRequest(
            "audio clip timing is invalid".into(),
        ));
    }
    if !audio.volume.is_finite() || !(0.0..=2.0).contains(&audio.volume) {
        return Err(VideoServiceError::InvalidRequest(
            "audio volume must be finite and between 0.0 and 2.0".into(),
        ));
    }
    if audio.fade_in_ms > MAX_DURATION_MS || audio.fade_out_ms > MAX_DURATION_MS {
        return Err(VideoServiceError::InvalidRequest(
            "audio fade duration is invalid".into(),
        ));
    }
    Ok(())
}

fn resolve_gallery_pip_format(
    media_type: &str,
    image_bytes: &[u8],
) -> Result<(&'static str, &'static str), VideoServiceError> {
    let normalized = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let guessed = image::guess_format(image_bytes).ok();
    match (normalized.as_str(), guessed) {
        ("image/png", _) | ("", Some(image::ImageFormat::Png)) => Ok(("png", "image/png")),
        ("image/jpeg" | "image/jpg", _) | ("", Some(image::ImageFormat::Jpeg)) => {
            Ok(("jpg", "image/jpeg"))
        }
        ("image/webp", _) | ("", Some(image::ImageFormat::WebP)) => Ok(("webp", "image/webp")),
        (_, Some(image::ImageFormat::Png)) => Ok(("png", "image/png")),
        (_, Some(image::ImageFormat::Jpeg)) => Ok(("jpg", "image/jpeg")),
        (_, Some(image::ImageFormat::WebP)) => Ok(("webp", "image/webp")),
        _ => Err(VideoServiceError::InvalidRequest(
            "supported PiP image formats are image/png, image/jpeg, and image/webp".into(),
        )),
    }
}

fn sanitize_pip_display_name(raw: &str, extension: &str) -> String {
    let base = raw
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return format!("sticker.{extension}");
    }
    trimmed.chars().take(200).collect()
}

fn ensure_extension_for_name(name: &str, extension: &str) -> String {
    let has_matching = name
        .rsplit_once('.')
        .is_some_and(|(_, ext)| is_image_extension(ext));
    if has_matching && name.chars().count() <= 200 {
        return name.to_owned();
    }
    let suffix = format!(".{extension}");
    let max_stem = 200usize.saturating_sub(suffix.len());
    let stem: String = name.chars().take(max_stem).collect();
    format!("{stem}{suffix}")
}

fn normalize_pip_keyframes(keyframes: &mut Vec<PipKeyframe>) {
    keyframes.sort_by_key(|kf| kf.time_ms);
    // Keep the latest keyframe when duplicate timestamps exist.
    let mut deduped: Vec<PipKeyframe> = Vec::with_capacity(keyframes.len());
    for kf in keyframes.drain(..) {
        if let Some(last) = deduped.last_mut() {
            if last.time_ms == kf.time_ms {
                *last = kf;
                continue;
            }
        }
        deduped.push(kf);
    }
    *keyframes = deduped;
}

fn validate_pip_clip(pip: &VideoPipClip) -> Result<(), VideoServiceError> {
    if pip.id.trim().is_empty() || pip.id.len() > 128 || pip.id.chars().any(char::is_control) {
        return Err(VideoServiceError::InvalidRequest(
            "PiP clip id is invalid".into(),
        ));
    }
    if pip.name.trim().is_empty()
        || pip.name.chars().any(char::is_control)
        || pip.name.chars().count() > 200
    {
        return Err(VideoServiceError::InvalidRequest(
            "PiP clip name is invalid".into(),
        ));
    }
    Uuid::parse_str(&pip.media_id)
        .map_err(|_| VideoServiceError::InvalidRequest("PiP media_id is invalid".into()))?;
    if pip.duration_ms == 0
        || pip.duration_ms > MAX_DURATION_MS
        || pip.start_ms > MAX_DURATION_MS
        || pip.start_ms.saturating_add(pip.duration_ms) > MAX_DURATION_MS
    {
        return Err(VideoServiceError::InvalidRequest(
            "PiP clip timing is invalid".into(),
        ));
    }
    if !pip.x_norm.is_finite()
        || !(0.0..=1.0).contains(&pip.x_norm)
        || !pip.y_norm.is_finite()
        || !(0.0..=1.0).contains(&pip.y_norm)
    {
        return Err(VideoServiceError::InvalidRequest(
            "PiP coordinates must be finite and within 0.0..=1.0".into(),
        ));
    }
    if !pip.scale.is_finite() || !(0.05..=2.0).contains(&pip.scale) {
        return Err(VideoServiceError::InvalidRequest(
            "PiP scale must be finite and between 0.05 and 2.0".into(),
        ));
    }
    if !pip.opacity.is_finite() || !(0.0..=1.0).contains(&pip.opacity) {
        return Err(VideoServiceError::InvalidRequest(
            "PiP opacity must be finite and between 0.0 and 1.0".into(),
        ));
    }
    if pip.keyframes.len() > MAX_PIP_KEYFRAMES {
        return Err(VideoServiceError::InvalidRequest(
            "PiP keyframe limit reached".into(),
        ));
    }
    for kf in &pip.keyframes {
        if kf.time_ms > MAX_DURATION_MS {
            return Err(VideoServiceError::InvalidRequest(
                "PiP keyframe time_ms exceeds maximum duration".into(),
            ));
        }
        if !kf.x_norm.is_finite()
            || !(0.0..=1.0).contains(&kf.x_norm)
            || !kf.y_norm.is_finite()
            || !(0.0..=1.0).contains(&kf.y_norm)
        {
            return Err(VideoServiceError::InvalidRequest(
                "PiP keyframe coordinates must be finite and within 0.0..=1.0".into(),
            ));
        }
        if !kf.scale.is_finite() || !(0.05..=2.0).contains(&kf.scale) {
            return Err(VideoServiceError::InvalidRequest(
                "PiP keyframe scale must be finite and between 0.05 and 2.0".into(),
            ));
        }
        if !kf.opacity.is_finite() || !(0.0..=1.0).contains(&kf.opacity) {
            return Err(VideoServiceError::InvalidRequest(
                "PiP keyframe opacity must be finite and between 0.0 and 1.0".into(),
            ));
        }
    }
    Ok(())
}

fn parse_srt_timestamp_ms(raw: &str) -> Option<u64> {
    let token = raw.trim().split_whitespace().next()?;
    let (hms, frac_opt) = if let Some((l, r)) = token.split_once(',') {
        (l, Some(r))
    } else if let Some((l, r)) = token.split_once('.') {
        (l, Some(r))
    } else {
        (token, None)
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (
            h.parse::<u64>().ok()?,
            m.parse::<u64>().ok()?,
            s.parse::<u64>().ok()?,
        ),
        [m, s] => (0u64, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
        _ => return None,
    };
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    let millis = match frac_opt {
        None => 0u64,
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match frac.len() {
                1 => frac.parse::<u64>().ok()? * 100,
                2 => frac.parse::<u64>().ok()? * 10,
                _ => frac[..3].parse::<u64>().ok()?,
            }
        }
    };
    let total_secs = hours
        .checked_mul(3600)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)?;
    let total_ms = total_secs.checked_mul(1000)?.checked_add(millis)?;
    (total_ms <= MAX_DURATION_MS).then_some(total_ms)
}

fn parse_srt_timing_line(line: &str) -> Option<(u64, u64)> {
    let (left, right) = line.split_once("-->")?;
    let start_ms = parse_srt_timestamp_ms(left)?;
    let end_ms = parse_srt_timestamp_ms(right)?;
    (start_ms < end_ms).then_some((start_ms, end_ms))
}

fn format_srt_timestamp_ms(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let rem = ms % 3_600_000;
    let minutes = rem / 60_000;
    let rem = rem % 60_000;
    let seconds = rem / 1000;
    let millis = rem % 1000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

fn sanitize_subtitle_text(lines: &[String]) -> Option<String> {
    let joined = lines
        .iter()
        .map(|line| {
            line.chars()
                .filter(|&c| !c.is_control())
                .collect::<String>()
        })
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(500).collect())
}

/// Parses standard `.srt` subtitle content (`HH:MM:SS,mmm --> HH:MM:SS,mmm` + multi-line text)
/// into `VideoTextOverlay` entries ready for the T1 subtitle track.
pub fn parse_srt_to_overlays(srt: &str) -> Vec<VideoTextOverlay> {
    let normalized = srt
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut overlays = Vec::new();
    let mut current_timing: Option<(u64, u64)> = None;
    let mut current_lines: Vec<String> = Vec::new();

    let flush = |timing: &mut Option<(u64, u64)>,
                 lines: &mut Vec<String>,
                 out: &mut Vec<VideoTextOverlay>| {
        if let Some((start_ms, end_ms)) = timing.take() {
            if let Some(text) = sanitize_subtitle_text(lines) {
                out.push(VideoTextOverlay {
                    id: Uuid::new_v4().to_string(),
                    text,
                    start_ms,
                    end_ms,
                    x_ratio: 0.5,
                    y_ratio: 0.84,
                    font_size: 44,
                    color: "#F4F2FF".to_owned(),
                    bg_color: None,
                    style: "subtitle".to_owned(),
                });
            }
        }
        lines.clear();
    };

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            flush(&mut current_timing, &mut current_lines, &mut overlays);
            continue;
        }
        if let Some(next_timing) = parse_srt_timing_line(trimmed) {
            if current_timing.is_some() {
                // If cues were not separated by a blank line, strip a trailing pure-numeric index line.
                if current_lines.len() >= 2
                    && current_lines
                        .last()
                        .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
                {
                    current_lines.pop();
                }
                flush(&mut current_timing, &mut current_lines, &mut overlays);
            }
            current_timing = Some(next_timing);
            continue;
        }
        if current_timing.is_some() {
            current_lines.push(trimmed.to_owned());
        }
    }
    flush(&mut current_timing, &mut current_lines, &mut overlays);
    overlays
}

/// Exports `VideoTextOverlay` entries as standard `.srt` subtitle format sorted by time.
pub fn export_overlays_to_srt(overlays: &[VideoTextOverlay]) -> String {
    let mut valid: Vec<(usize, &VideoTextOverlay)> = overlays
        .iter()
        .enumerate()
        .filter(|(_, ov)| !ov.text.trim().is_empty() && ov.start_ms < ov.end_ms)
        .collect();
    valid.sort_by_key(|(idx, ov)| (ov.start_ms, ov.end_ms, *idx));

    let mut blocks = Vec::with_capacity(valid.len());
    for (seq, (_, ov)) in valid.into_iter().enumerate() {
        let clean_text = ov
            .text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .trim()
            .to_owned();
        if clean_text.is_empty() {
            continue;
        }
        let start = format_srt_timestamp_ms(ov.start_ms);
        let end = format_srt_timestamp_ms(ov.end_ms);
        blocks.push(format!("{}\n{start} --> {end}\n{clean_text}", seq + 1));
    }
    if blocks.is_empty() {
        String::new()
    } else {
        format!("{}\n", blocks.join("\n\n"))
    }
}

fn apply_edit_to_project(
    project: &mut VideoProject,
    edit: VideoEdit,
) -> Result<(), VideoServiceError> {
    match edit {
        VideoEdit::Trim {
            clip_id,
            start_ms,
            end_ms,
        } => {
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            if start_ms >= end_ms || end_ms > clip.source_duration_ms {
                return Err(VideoServiceError::InvalidRequest(
                    "trim points must satisfy 0 <= start_ms < end_ms <= source duration".into(),
                ));
            }
            clip.in_ms = start_ms;
            clip.out_ms = end_ms;
        }
        VideoEdit::Split { clip_id, at_ms } => {
            if project.clips.len() >= MAX_CLIPS {
                return Err(VideoServiceError::InvalidRequest(
                    "project clip limit reached".into(),
                ));
            }
            let index = project
                .clips
                .iter()
                .position(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            let original = project.clips[index].clone();
            let length = original.out_ms - original.in_ms;
            if at_ms == 0 || at_ms >= length {
                return Err(VideoServiceError::InvalidRequest(
                    "split point must be inside the trimmed clip".into(),
                ));
            }
            let cut = original.in_ms + at_ms;
            project.clips[index].out_ms = cut;
            let mut right = original;
            right.id = Uuid::new_v4().to_string();
            right.in_ms = cut;
            right.transition_in = None;
            project.clips.insert(index + 1, right);
        }
        VideoEdit::Reorder { clip_id, to_index } => {
            let from = project
                .clips
                .iter()
                .position(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            if to_index >= project.clips.len() {
                return Err(VideoServiceError::InvalidRequest(
                    "to_index is outside the project clip list".into(),
                ));
            }
            let clip = project.clips.remove(from);
            project.clips.insert(to_index, clip);
        }
        VideoEdit::Delete { clip_id } => {
            let index = project
                .clips
                .iter()
                .position(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            project.clips.remove(index);
        }
        VideoEdit::Zoom { scale } => {
            if !scale.is_finite() || !(1.0..=500.0).contains(&scale) {
                return Err(VideoServiceError::InvalidRequest(
                    "zoom scale must be finite and between 1 and 500".into(),
                ));
            }
            project.zoom = scale;
        }
        VideoEdit::SetEffects { clip_id, effects } => {
            if !effects.brightness.is_finite()
                || !effects.contrast.is_finite()
                || !effects.saturation.is_finite()
                || !effects.blur.is_finite()
                || !effects.vignette.is_finite()
                || !effects.sharpen.is_finite()
            {
                return Err(VideoServiceError::InvalidRequest(
                    "effect parameters must be finite".into(),
                ));
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.effects = effects.clamped();
        }
        VideoEdit::SetTransition {
            clip_id,
            transition,
        } => {
            if let Some(t) = &transition {
                validate_transition(t)?;
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.transition_in = transition.filter(|t| t.kind != VideoTransitionKind::None);
        }
        VideoEdit::SetSpeed { clip_id, speed } => {
            if !speed.is_finite() || !(0.25..=4.0).contains(&speed) {
                return Err(VideoServiceError::InvalidRequest(
                    "speed must be finite and between 0.25 and 4.0".into(),
                ));
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.speed = speed;
        }
        VideoEdit::SetVolume { clip_id, volume } => {
            if !volume.is_finite() || !(0.0..=2.0).contains(&volume) {
                return Err(VideoServiceError::InvalidRequest(
                    "volume must be finite and between 0.0 and 2.0".into(),
                ));
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.volume = volume;
        }
        VideoEdit::SetKenBurns { clip_id, motion } => {
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.ken_burns = motion;
        }
        VideoEdit::SetClipDuration {
            clip_id,
            duration_ms,
        } => {
            if !(100..=MAX_DURATION_MS).contains(&duration_ms) {
                return Err(VideoServiceError::InvalidRequest(
                    "duration_ms must be between 100 and 7 days".into(),
                ));
            }
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            if !clip.is_image() {
                return Err(VideoServiceError::InvalidRequest(
                    "set_clip_duration is only supported for static image clips".into(),
                ));
            }
            clip.source_duration_ms = duration_ms;
            clip.in_ms = 0;
            clip.out_ms = duration_ms;
        }
        VideoEdit::AddOverlay { mut overlay } => {
            if project.overlays.len() >= MAX_OVERLAYS {
                return Err(VideoServiceError::InvalidRequest(
                    "project overlay limit reached".into(),
                ));
            }
            if overlay.id.trim().is_empty() {
                overlay.id = Uuid::new_v4().to_string();
            }
            validate_overlay(&overlay)?;
            if project.overlays.iter().any(|item| item.id == overlay.id) {
                return Err(VideoServiceError::InvalidRequest(
                    "overlay id already exists".into(),
                ));
            }
            project.overlays.push(overlay);
        }
        VideoEdit::UpdateOverlay { overlay } => {
            validate_overlay(&overlay)?;
            let slot = project
                .overlays
                .iter_mut()
                .find(|item| item.id == overlay.id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            *slot = overlay;
        }
        VideoEdit::RemoveOverlay { overlay_id } => {
            let index = project
                .overlays
                .iter()
                .position(|item| item.id == overlay_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            project.overlays.remove(index);
        }
        VideoEdit::AddAudio { mut audio } => {
            if project.audio_clips.len() >= MAX_AUDIO_CLIPS {
                return Err(VideoServiceError::InvalidRequest(
                    "project audio clip limit reached".into(),
                ));
            }
            if audio.id.trim().is_empty() {
                audio.id = Uuid::new_v4().to_string();
            }
            validate_audio_clip(&audio)?;
            if project.audio_clips.iter().any(|item| item.id == audio.id) {
                return Err(VideoServiceError::InvalidRequest(
                    "audio clip id already exists".into(),
                ));
            }
            project.audio_clips.push(audio);
        }
        VideoEdit::RemoveAudio { audio_id } => {
            let index = project
                .audio_clips
                .iter()
                .position(|item| item.id == audio_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            project.audio_clips.remove(index);
        }
        VideoEdit::SetCanvasSpec { spec } => {
            validate_canvas_spec(&spec)?;
            project.canvas = spec;
        }
        VideoEdit::DuplicateClip { clip_id } => {
            if project.clips.len() >= MAX_CLIPS {
                return Err(VideoServiceError::InvalidRequest(
                    "project clip limit reached".into(),
                ));
            }
            let index = project
                .clips
                .iter()
                .position(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            let mut cloned = project.clips[index].clone();
            cloned.id = Uuid::new_v4().to_string();
            project.clips.insert(index + 1, cloned);
        }
        VideoEdit::SetClipMute { clip_id, muted } => {
            let clip = project
                .clips
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            clip.muted = muted;
        }
        VideoEdit::MoveOverlay {
            overlay_id,
            start_ms,
            end_ms,
        } => {
            if start_ms >= end_ms || end_ms > MAX_DURATION_MS {
                return Err(VideoServiceError::InvalidRequest(
                    "overlay start_ms must be less than end_ms".into(),
                ));
            }
            let overlay = project
                .overlays
                .iter_mut()
                .find(|item| item.id == overlay_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            overlay.start_ms = start_ms;
            overlay.end_ms = end_ms;
        }
        VideoEdit::UpdateAudio { mut audio } => {
            let slot = project
                .audio_clips
                .iter_mut()
                .find(|item| item.id == audio.id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            if audio.media_id.trim().is_empty() {
                audio.media_id = slot.media_id.clone();
                audio.source_duration_ms = slot.source_duration_ms;
            } else if audio.source_duration_ms == 0 && audio.media_id == slot.media_id {
                audio.source_duration_ms = slot.source_duration_ms;
            }
            if audio.name.trim().is_empty() {
                audio.name = slot.name.clone();
            }
            validate_audio_clip(&audio)?;
            *slot = audio;
        }
        VideoEdit::AddPip { mut pip } => {
            if project.pip_clips.len() >= MAX_PIP_CLIPS {
                return Err(VideoServiceError::InvalidRequest(
                    "project PiP clip limit reached".into(),
                ));
            }
            if pip.id.trim().is_empty() {
                pip.id = Uuid::new_v4().to_string();
            }
            normalize_pip_keyframes(&mut pip.keyframes);
            validate_pip_clip(&pip)?;
            if project.pip_clips.iter().any(|item| item.id == pip.id) {
                return Err(VideoServiceError::InvalidRequest(
                    "PiP clip id already exists".into(),
                ));
            }
            project.pip_clips.push(pip);
        }
        VideoEdit::UpdatePip { mut pip } => {
            let slot = project
                .pip_clips
                .iter_mut()
                .find(|item| item.id == pip.id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            if pip.media_id.trim().is_empty() {
                pip.media_id = slot.media_id.clone();
            }
            if pip.name.trim().is_empty() {
                pip.name = slot.name.clone();
            }
            if pip.duration_ms == 0 {
                pip.duration_ms = slot.duration_ms;
            }
            normalize_pip_keyframes(&mut pip.keyframes);
            validate_pip_clip(&pip)?;
            *slot = pip;
        }
        VideoEdit::RemovePip { pip_id } => {
            let index = project
                .pip_clips
                .iter()
                .position(|item| item.id == pip_id)
                .ok_or(VideoServiceError::ProjectNotFound)?;
            project.pip_clips.remove(index);
        }
        VideoEdit::ImportSrt { srt, replace } => {
            let parsed = parse_srt_to_overlays(&srt);
            if parsed.is_empty() {
                return Err(VideoServiceError::InvalidRequest(
                    "SRT subtitle content contains no valid entries".into(),
                ));
            }
            let target_len = if replace {
                parsed.len()
            } else {
                project.overlays.len().saturating_add(parsed.len())
            };
            if target_len > MAX_OVERLAYS {
                return Err(VideoServiceError::InvalidRequest(
                    "project overlay limit reached".into(),
                ));
            }
            for overlay in &parsed {
                validate_overlay(overlay)?;
            }
            if replace {
                project.overlays = parsed;
            } else {
                project.overlays.extend(parsed);
            }
        }
    }
    Ok(())
}

fn load_asset(db: &Connection, asset_id: &str) -> Result<Option<MediaRecord>, VideoServiceError> {
    db.query_row(
        "SELECT id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind FROM video_assets WHERE id=?1",
        [asset_id],
        |row| {
            Ok(MediaRecord {
                id: row.get(0)?,
                stored_name: row.get(1)?,
                file_name: row.get(2)?,
                extension: row.get(3)?,
                media_type: row.get(4)?,
                byte_len: row.get::<_, i64>(5)?.max(0) as u64,
                duration_ms: row.get::<_, Option<i64>>(6)?.map(|value| value.max(0) as u64),
                kind: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(VideoServiceError::from)
}

fn parse_probe(value: &Value) -> Result<MediaProbe, VideoServiceError> {
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .ok_or(VideoServiceError::InvalidMedia)?;
    let video = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"))
        .ok_or(VideoServiceError::InvalidMedia)?;
    let width = video
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(VideoServiceError::InvalidMedia)?;
    let height = video
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or(VideoServiceError::InvalidMedia)?;
    let duration_ms = parse_format_duration_ms(value)?;
    let has_audio = streams
        .iter()
        .any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    Ok(MediaProbe {
        duration_ms,
        width,
        height,
        has_audio,
    })
}

fn parse_audio_probe(value: &Value) -> Result<u64, VideoServiceError> {
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .ok_or(VideoServiceError::InvalidMedia)?;
    let has_audio = streams
        .iter()
        .any(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    if !has_audio {
        return Err(VideoServiceError::InvalidMedia);
    }
    parse_format_duration_ms(value)
}

fn parse_format_duration_ms(value: &Value) -> Result<u64, VideoServiceError> {
    let duration = value
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(|item| {
            item.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| item.as_f64())
        })
        .filter(|seconds| {
            seconds.is_finite() && *seconds > 0.0 && *seconds <= (MAX_DURATION_MS as f64 / 1000.0)
        })
        .ok_or(VideoServiceError::InvalidMedia)?;
    Ok((duration * 1000.0).round().max(1.0) as u64)
}

fn output_dimensions(width: u32, height: u32) -> Result<(u32, u32), VideoServiceError> {
    if width == 0 || height == 0 {
        return Err(VideoServiceError::InvalidMedia);
    }
    let max_edge = width.max(height);
    let ratio = (MAX_DIMENSION as f64 / max_edge as f64).min(1.0);
    let scaled_width = (((width as f64 * ratio).floor() as u32).max(2)) & !1;
    let scaled_height = (((height as f64 * ratio).floor() as u32).max(2)) & !1;
    Ok((scaled_width, scaled_height))
}

fn effective_transition(clip: &VideoClip) -> Option<(&'static str, u64)> {
    let t = clip.transition_in.as_ref()?;
    let name = t.kind.xfade_name()?;
    if t.duration_ms == 0 {
        return None;
    }
    Some((name, t.duration_ms.clamp(50, 5000)))
}

fn clip_uses_zoompan(clip: &VideoClip) -> bool {
    clip.is_image() && clip.ken_burns != KenBurnsMotion::None
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineClipLayout {
    pub start_ms: u64,
    pub end_ms: u64,
    pub effective_duration_ms: u64,
    pub effective_transition_ms: u64,
    pub(crate) start_sec: f64,
    pub(crate) eff_dur_sec: f64,
    pub(crate) transition_sec: f64,
    pub(crate) xfade_name: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TimelineLayout {
    pub clips: Vec<TimelineClipLayout>,
    pub total_ms: u64,
}

fn clip_effective_duration_ms_f64(clip: &VideoClip) -> f64 {
    let raw_ms = clip.out_ms.saturating_sub(clip.in_ms);
    let speed = if clip.speed.is_finite() && clip.speed > 0.0 {
        clip.speed.clamp(0.25, 4.0) as f64
    } else {
        1.0
    };
    ((raw_ms as f64) / speed).max(40.0)
}

/// 统一计算 V1 轨道每段的起止时间、入场有效转场时长与总时长，供预览抽帧、预览条、
/// 进度估算与 FFmpeg `xfade`/`acrossfade` 滤镜图共享，杜绝多处系数打架与连续转场穿透。
pub fn compute_timeline_layout(clips: &[VideoClip], fps: u32) -> TimelineLayout {
    compute_timeline_layout_iter(clips.iter(), fps)
}

fn compute_timeline_layout_iter<'a>(
    clips: impl IntoIterator<Item = &'a VideoClip>,
    fps: u32,
) -> TimelineLayout {
    let fps = fps.clamp(10, 60);
    let frame_margin_sec = 2.0 / fps as f64;
    let mut items = Vec::new();
    let mut acc_sec = 0.0_f64;
    let mut prev_eff_dur_sec = 0.0_f64;
    let mut prev_t_sec = 0.0_f64;

    for (idx, clip) in clips.into_iter().enumerate() {
        let eff_dur_ms_f = clip_effective_duration_ms_f64(clip);
        let eff_dur_sec = eff_dur_ms_f / 1000.0;

        let (xfade_name, t_sec) = if idx == 0 {
            (None, 0.0)
        } else if let Some((name, req_ms)) = effective_transition(clip) {
            let requested_t = req_ms as f64 / 1000.0;
            let prev_avail = (prev_eff_dur_sec - prev_t_sec).max(0.0);
            let max_by_prev = (prev_avail * 0.45).min((prev_avail - frame_margin_sec).max(0.0));
            let max_by_cur = (eff_dur_sec * 0.45).min((eff_dur_sec - frame_margin_sec).max(0.0));
            let clamped = requested_t.min(max_by_prev).min(max_by_cur);
            if clamped < 0.05 {
                (None, 0.0)
            } else {
                (Some(name), clamped)
            }
        } else {
            (None, 0.0)
        };

        let start_sec = (acc_sec - t_sec).max(0.0);
        let end_sec = start_sec + eff_dur_sec;

        items.push(TimelineClipLayout {
            start_ms: (start_sec * 1000.0).round() as u64,
            end_ms: (end_sec * 1000.0).round() as u64,
            effective_duration_ms: eff_dur_ms_f.round() as u64,
            effective_transition_ms: (t_sec * 1000.0).round() as u64,
            start_sec,
            eff_dur_sec,
            transition_sec: t_sec,
            xfade_name,
        });

        acc_sec = end_sec;
        prev_eff_dur_sec = eff_dur_sec;
        prev_t_sec = t_sec;
    }

    let total_ms = if items.is_empty() {
        0
    } else {
        (acc_sec * 1000.0).round().max(1.0) as u64
    };

    TimelineLayout {
        clips: items,
        total_ms,
    }
}

fn locate_clip_at_timeline_ms(clips: &[VideoClip], fps: u32, at_ms: u64) -> (&VideoClip, u64) {
    let layout = compute_timeline_layout(clips, fps);
    for (idx, slot) in layout.clips.iter().enumerate() {
        let clip = &clips[idx];
        if at_ms < slot.end_ms || idx + 1 == clips.len() {
            let local_ms = at_ms
                .saturating_sub(slot.start_ms)
                .min(slot.effective_duration_ms);
            let speed = if clip.speed.is_finite() && clip.speed > 0.0 {
                clip.speed.clamp(0.25, 4.0) as f64
            } else {
                1.0
            };
            let src_delta = ((local_ms as f64) * speed).round() as u64;
            let max_src = clip.out_ms.saturating_sub(1).max(clip.in_ms);
            let src_offset = clip.in_ms.saturating_add(src_delta).min(max_src);
            return (clip, src_offset);
        }
    }
    let first = &clips[0];
    (first, first.in_ms)
}

fn estimate_timeline_duration_ms(sources: &[(VideoClip, PathBuf, MediaProbe)], fps: u32) -> u64 {
    compute_timeline_layout_iter(sources.iter().map(|(clip, _, _)| clip), fps)
        .total_ms
        .max(1)
}

fn compile_atempo_chain(speed: f32) -> Vec<String> {
    let mut rem = speed.clamp(0.25, 4.0) as f64;
    let mut parts = Vec::new();
    while rem > 2.0 + 1e-4 {
        parts.push("atempo=2.0000".to_owned());
        rem /= 2.0;
    }
    while rem < 0.5 - 1e-4 {
        parts.push("atempo=0.5000".to_owned());
        rem /= 0.5;
    }
    if (rem - 1.0).abs() > 1e-3 {
        parts.push(format!("atempo={rem:.4}"));
    }
    parts
}

/// Compiles validated numeric `VideoEffect` parameters into FFmpeg video filters.
/// Only static filter names and formatted finite numbers are ever emitted.
fn compile_video_effect_filters(effects: &VideoEffect) -> Vec<String> {
    let e = effects.clamped();
    let mut out = Vec::new();

    match e.preset {
        VideoFilterPreset::None => {}
        VideoFilterPreset::Moonlight => {
            out.push("colorbalance=rs=-0.06:gs=-0.02:bs=0.14:rm=-0.05:gm=0.01:bm=0.10:rh=-0.02:gh=0.02:bh=0.12".to_owned());
            out.push("eq=contrast=1.080:saturation=0.920".to_owned());
        }
        VideoFilterPreset::Cinematic => {
            out.push("colorbalance=rs=-0.05:gs=0.01:bs=0.08:rh=0.10:gh=0.03:bh=-0.06".to_owned());
            out.push("eq=contrast=1.140:saturation=1.080".to_owned());
        }
        VideoFilterPreset::Vintage => {
            out.push("colorchannelmixer=.393:.769:.189:0:.349:.686:.168:0:.272:.534:.131".to_owned());
            out.push("eq=brightness=0.020:contrast=0.950:saturation=0.820".to_owned());
        }
        VideoFilterPreset::Cyber => {
            out.push("colorbalance=rs=0.08:gs=-0.05:bs=0.16:rh=0.12:gh=-0.04:bh=0.18".to_owned());
            out.push("eq=contrast=1.180:saturation=1.450".to_owned());
        }
        VideoFilterPreset::Bw => {
            out.push("hue=s=0".to_owned());
            out.push("eq=contrast=1.200".to_owned());
        }
    }

    if e.brightness.abs() >= 0.005
        || (e.contrast - 1.0).abs() >= 0.005
        || (e.saturation - 1.0).abs() >= 0.005
    {
        out.push(format!(
            "eq=brightness={:.3}:contrast={:.3}:saturation={:.3}",
            e.brightness, e.contrast, e.saturation
        ));
    }
    if e.blur >= 0.05 {
        out.push(format!("gblur=sigma={:.2}", e.blur));
    }
    if e.sharpen >= 0.01 {
        out.push(format!("unsharp=5:5:{:.2}:5:5:0.0", e.sharpen));
    }
    if e.vignette >= 0.01 {
        let angle = 0.25 + e.vignette * 1.15;
        out.push(format!("vignette=angle={angle:.3}"));
    }
    if e.flip_h {
        out.push("hflip".to_owned());
    }
    if e.flip_v {
        out.push("vflip".to_owned());
    }
    out
}

/// Validates `#RRGGBB` or `#RRGGBBAA` hex color strings and converts them to FFmpeg `0xRRGGBB[@alpha]` form.
fn parse_hex_color_ffmpeg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(format!("0x{}", hex.to_ascii_uppercase())),
        8 => {
            let rgb = hex[..6].to_ascii_uppercase();
            let alpha_byte = u8::from_str_radix(&hex[6..8], 16).ok()?;
            let alpha = (alpha_byte as f64) / 255.0;
            Some(format!("0x{rgb}@{alpha:.2}"))
        }
        _ => None,
    }
}

fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s.into_owned()
    }
}

/// Escapes a filesystem path for safe embedding inside single-quoted FFmpeg filter options
/// (`fontfile='...'` / `textfile='...'`), accounting for FFmpeg's two-level filtergraph parser.
fn escape_ffmpeg_filter_path(path: &Path) -> String {
    let normalized = strip_verbatim_prefix(path).replace('\\', "/");
    let mut out = String::with_capacity(normalized.len() + 8);
    for ch in normalized.chars() {
        match ch {
            ':' => out.push_str(r"\:"),
            '\'' => out.push_str(r"'\\\''"),
            _ => out.push(ch),
        }
    }
    out
}

fn resolve_cjk_font_path() -> Option<PathBuf> {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhbd.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    for candidate in candidates {
        let p = PathBuf::from(candidate);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn compile_overlay_drawtext(spec: &OverlayRenderSpec, font_path: Option<&Path>) -> String {
    let ov = &spec.overlay;
    let start = ov.start_ms as f64 / 1000.0;
    let end = ov.end_ms as f64 / 1000.0;
    let xr = ov.x_ratio.clamp(0.05, 0.95);
    let yr = ov.y_ratio.clamp(0.05, 0.95);
    let font_size = ov.font_size.clamp(12, 200);
    let color = parse_hex_color_ffmpeg(&ov.color).unwrap_or_else(|| "0xF4F2FF".to_owned());
    let custom_bg = ov
        .bg_color
        .as_deref()
        .and_then(parse_hex_color_ffmpeg);

    let mut parts = Vec::new();
    if let Some(font) = font_path {
        parts.push(format!("fontfile='{}'", escape_ffmpeg_filter_path(font)));
    }
    parts.push(format!(
        "textfile='{}'",
        escape_ffmpeg_filter_path(&spec.text_file)
    ));
    parts.push(format!("fontsize={font_size}"));
    parts.push(format!("fontcolor={color}"));
    parts.push(format!("x='(w*{xr:.4}-text_w/2)'"));

    match ov.style.as_str() {
        "title" => {
            parts.push(format!("y='(h*{yr:.4}-text_h/2)'"));
            parts.push("borderw=3:bordercolor=0x090C1C@0.85".to_owned());
            parts.push("shadowx=0:shadowy=4:shadowcolor=0x000000@0.65".to_owned());
            if let Some(bg) = custom_bg {
                parts.push(format!("box=1:boxcolor={bg}:boxborderw=14"));
            }
        }
        "badge" => {
            parts.push(format!("y='(h*{yr:.4}-text_h/2)'"));
            let bg = custom_bg.unwrap_or_else(|| "0x635BFF@0.85".to_owned());
            parts.push(format!("box=1:boxcolor={bg}:boxborderw=14"));
            parts.push("shadowx=0:shadowy=2:shadowcolor=0x000000@0.45".to_owned());
        }
        "kinetic" => {
            parts.push(format!(
                "y='(h*{yr:.4}-text_h/2)+24*max(0,1-(t-{start:.3})/0.25)'"
            ));
            parts.push(format!(
                "alpha='if(lt(t-{start:.3},0.22),(t-{start:.3})/0.22,1)'"
            ));
            parts.push("borderw=2:bordercolor=0x090C1C@0.80".to_owned());
            parts.push("shadowx=0:shadowy=3:shadowcolor=0x000000@0.60".to_owned());
            if let Some(bg) = custom_bg {
                parts.push(format!("box=1:boxcolor={bg}:boxborderw=12"));
            }
        }
        _ => {
            // "subtitle" default
            parts.push(format!("y='(h*{yr:.4}-text_h/2)'"));
            let bg = custom_bg.unwrap_or_else(|| "0x090C1C@0.62".to_owned());
            parts.push(format!("box=1:boxcolor={bg}:boxborderw=12"));
            parts.push("shadowx=0:shadowy=2:shadowcolor=0x000000@0.55".to_owned());
        }
    }

    parts.push(format!("enable='between(t,{start:.3},{end:.3})'"));
    format!("drawtext={}", parts.join(":"))
}

fn is_constant_series(points: &[(f64, f64)]) -> bool {
    let Some(first) = points.first() else {
        return true;
    };
    points.iter().all(|(_, v)| (v - first.1).abs() < 1e-4)
}

/// Builds a safe, purely numeric FFmpeg piecewise-linear expression over `time_var` (`"t"` or `"T"`).
fn compile_piecewise_linear_expr(points: &[(f64, f64)], time_var: &str) -> String {
    if points.is_empty() {
        return "0.0000".to_owned();
    }
    if points.len() == 1 || is_constant_series(points) {
        return format!("{:.4}", points[0].1);
    }

    // Deduplicate identical timestamps (keep last value) and ensure ascending order.
    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(points.len());
    for &(t, v) in points {
        if let Some(last) = clean.last_mut() {
            if (t - last.0).abs() < 1e-6 {
                last.1 = v;
                continue;
            }
        }
        clean.push((t, v));
    }
    if clean.len() == 1 || is_constant_series(&clean) {
        return format!("{:.4}", clean[0].1);
    }

    let mut expr = format!("{:.4}", clean.last().unwrap().1);
    for idx in (0..clean.len() - 1).rev() {
        let (t0, v0) = clean[idx];
        let (t1, v1) = clean[idx + 1];
        let dt = (t1 - t0).max(0.001);
        let dv = v1 - v0;
        let seg = if dv.abs() < 1e-5 {
            format!("{v0:.4}")
        } else {
            format!("({v0:.4}+({dv:.4})*({time_var}-{t0:.3})/{dt:.3})")
        };
        expr = format!("if(lt({time_var},{t1:.3}),{seg},{expr})");
    }
    let (t_first, v_first) = clean[0];
    format!("if(lt({time_var},{t_first:.3}),{v_first:.4},{expr})")
}

fn compile_pip_stage(
    pip: &VideoPipClip,
    input_idx: usize,
    pip_idx: usize,
    cur_v: &str,
    next_v: &str,
    width: u32,
) -> (String, String) {
    let start_sec = pip.start_ms as f64 / 1000.0;
    let end_sec = (pip.start_ms.saturating_add(pip.duration_ms) as f64) / 1000.0;

    let mut sorted_kfs = pip.keyframes.clone();
    normalize_pip_keyframes(&mut sorted_kfs);

    let (scale_filter, alpha_filter, x_expr, y_expr) = if sorted_kfs.is_empty() {
        let scale = pip.scale.clamp(0.05, 2.0) as f64;
        let target_w = (((width as f64) * scale).round() as u32).max(2) & !1;
        let opacity = pip.opacity.clamp(0.0, 1.0);
        let xn = pip.x_norm.clamp(0.0, 1.0);
        let yn = pip.y_norm.clamp(0.0, 1.0);
        (
            format!("scale={target_w}:-2:flags=lanczos"),
            format!("format=rgba,colorchannelmixer=aa={opacity:.3}"),
            format!("W*{xn:.4}-w/2"),
            format!("H*{yn:.4}-h/2"),
        )
    } else {
        let scale_pts: Vec<(f64, f64)> = sorted_kfs
            .iter()
            .map(|kf| {
                (
                    (pip.start_ms.saturating_add(kf.time_ms) as f64) / 1000.0,
                    kf.scale.clamp(0.05, 2.0) as f64,
                )
            })
            .collect();
        let op_pts: Vec<(f64, f64)> = sorted_kfs
            .iter()
            .map(|kf| {
                (
                    (pip.start_ms.saturating_add(kf.time_ms) as f64) / 1000.0,
                    kf.opacity.clamp(0.0, 1.0) as f64,
                )
            })
            .collect();
        let x_pts: Vec<(f64, f64)> = sorted_kfs
            .iter()
            .map(|kf| {
                (
                    (pip.start_ms.saturating_add(kf.time_ms) as f64) / 1000.0,
                    kf.x_norm.clamp(0.0, 1.0) as f64,
                )
            })
            .collect();
        let y_pts: Vec<(f64, f64)> = sorted_kfs
            .iter()
            .map(|kf| {
                (
                    (pip.start_ms.saturating_add(kf.time_ms) as f64) / 1000.0,
                    kf.y_norm.clamp(0.0, 1.0) as f64,
                )
            })
            .collect();

        let scale_filter = if is_constant_series(&scale_pts) {
            let target_w = (((width as f64) * scale_pts[0].1).round() as u32).max(2) & !1;
            format!("scale={target_w}:-2:flags=lanczos")
        } else {
            let scale_expr = compile_piecewise_linear_expr(&scale_pts, "t");
            format!(
                "scale=w='max(2,trunc({width}*({scale_expr})/2)*2)':h='max(2,trunc(ow/a/2)*2)':eval=frame:flags=lanczos"
            )
        };

        let alpha_filter = if is_constant_series(&op_pts) {
            format!("format=rgba,colorchannelmixer=aa={:.3}", op_pts[0].1)
        } else {
            let op_expr = compile_piecewise_linear_expr(&op_pts, "T");
            format!(
                "format=rgba,colorchannelmixer=aa=1.000,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='alpha(X,Y)*({op_expr})'"
            )
        };

        let x_val = compile_piecewise_linear_expr(&x_pts, "t");
        let y_val = compile_piecewise_linear_expr(&y_pts, "t");
        let x_expr = if is_constant_series(&x_pts) {
            format!("W*{x_val}-w/2")
        } else {
            format!("W*({x_val})-w/2")
        };
        let y_expr = if is_constant_series(&y_pts) {
            format!("H*{y_val}-h/2")
        } else {
            format!("H*({y_val})-h/2")
        };
        (scale_filter, alpha_filter, x_expr, y_expr)
    };

    let prep = format!("[{input_idx}:v:0]{scale_filter},{alpha_filter}[pip{pip_idx}]");
    let composite = format!(
        "[{cur_v}][pip{pip_idx}]overlay=x='{x_expr}':y='{y_expr}':eof_action=pass:enable='between(t,{start_sec:.3},{end_sec:.3})'[{next_v}]"
    );
    (prep, composite)
}

#[allow(dead_code)]
fn build_filter_graph(
    sources: &[(VideoClip, PathBuf, MediaProbe)],
    width: u32,
    height: u32,
) -> String {
    build_multitrack_filter_graph(sources, &[], &[], width, height, 30, None)
}

fn build_multitrack_filter_graph(
    sources: &[(VideoClip, PathBuf, MediaProbe)],
    overlays: &[OverlayRenderSpec],
    audio_sources: &[(VideoAudioClip, PathBuf)],
    width: u32,
    height: u32,
    fps: u32,
    font_path: Option<&Path>,
) -> String {
    build_multitrack_filter_graph_with_pips(
        sources,
        &[],
        overlays,
        audio_sources,
        width,
        height,
        fps,
        font_path,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_multitrack_filter_graph_with_pips(
    sources: &[(VideoClip, PathBuf, MediaProbe)],
    pip_sources: &[(VideoPipClip, PathBuf)],
    overlays: &[OverlayRenderSpec],
    audio_sources: &[(VideoAudioClip, PathBuf)],
    width: u32,
    height: u32,
    fps: u32,
    font_path: Option<&Path>,
) -> String {
    let mut filters = Vec::new();
    let fps = fps.clamp(10, 60);
    let layout = compute_timeline_layout_iter(sources.iter().map(|(clip, _, _)| clip), fps);

    // 1. Per-clip video & audio conditioning
    for (index, (clip, _, probe)) in sources.iter().enumerate() {
        let start = clip.in_ms as f64 / 1000.0;
        let end = clip.out_ms as f64 / 1000.0;
        let eff_dur = layout.clips[index].eff_dur_sec;
        let speed = clip.speed.clamp(0.25, 4.0);
        let volume = clip.volume.clamp(0.0, 2.0);

        let mut v_chain = Vec::new();
        if clip.is_image() {
            if clip_uses_zoompan(clip) {
                let frames = ((eff_dur * fps as f64).round() as u64).max(1);
                let denom = frames.saturating_sub(1).max(1);
                let w2 = ((width.saturating_mul(2)).min(MAX_DIMENSION)) & !1;
                let h2 = ((height.saturating_mul(2)).min(MAX_DIMENSION)) & !1;
                v_chain.push(format!(
                    "scale={w2}:{h2}:force_original_aspect_ratio=decrease,pad={w2}:{h2}:(ow-iw)/2:(oh-ih)/2:black,setsar=1"
                ));
                let zp = match clip.ken_burns {
                    KenBurnsMotion::ZoomIn => format!(
                        "zoompan=z='1+0.18*on/{denom}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d={frames}:s={width}x{height}:fps={fps}"
                    ),
                    KenBurnsMotion::ZoomOut => format!(
                        "zoompan=z='1.18-0.18*on/{denom}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d={frames}:s={width}x{height}:fps={fps}"
                    ),
                    KenBurnsMotion::PanLeft => format!(
                        "zoompan=z='1.15':x='(iw-iw/zoom)*(1-on/{denom})':y='ih/2-(ih/zoom/2)':d={frames}:s={width}x{height}:fps={fps}"
                    ),
                    KenBurnsMotion::PanRight => format!(
                        "zoompan=z='1.15':x='(iw-iw/zoom)*(on/{denom})':y='ih/2-(ih/zoom/2)':d={frames}:s={width}x{height}:fps={fps}"
                    ),
                    KenBurnsMotion::None => unreachable!(),
                };
                v_chain.push(zp);
                v_chain.push(format!("trim=duration={eff_dur:.3},setpts=PTS-STARTPTS"));
            } else {
                v_chain.push(format!(
                    "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,fps={fps},trim=duration={eff_dur:.3},setpts=PTS-STARTPTS"
                ));
            }
        } else {
            v_chain.push(format!("trim=start={start:.3}:end={end:.3},setpts=PTS-STARTPTS"));
            if (speed - 1.0).abs() > 0.001 {
                v_chain.push(format!("setpts=PTS/{speed:.4}"));
            }
            v_chain.push(format!(
                "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,fps={fps}"
            ));
        }

        v_chain.extend(compile_video_effect_filters(&clip.effects));
        v_chain.push(format!("format=yuv420p,settb=1/{fps}"));
        filters.push(format!("[{index}:v:0]{}[v{index}]", v_chain.join(",")));

        if !clip.is_image() && probe.has_audio && !clip.muted {
            let mut a_chain = vec![format!(
                "atrim=start={start:.3}:end={end:.3},asetpts=PTS-STARTPTS"
            )];
            if (speed - 1.0).abs() > 0.001 {
                a_chain.extend(compile_atempo_chain(speed));
            }
            if (volume - 1.0).abs() > 0.005 {
                a_chain.push(format!("volume={volume:.3}"));
            }
            a_chain.push("aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo".to_owned());
            a_chain.push(format!(
                "apad=whole_dur={eff_dur:.3},atrim=0:{eff_dur:.3},asetpts=PTS-STARTPTS"
            ));
            filters.push(format!("[{index}:a:0]{}[a{index}]", a_chain.join(",")));
        } else {
            let silent_dur = eff_dur.max(0.04);
            filters.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000:d={silent_dur:.3},aformat=sample_fmts=fltp:channel_layouts=stereo[a{index}]"
            ));
        }
    }

    // 2. Stitch main V1/A0 timeline (xfade + acrossfade when transitions exist, otherwise fast concat)
    let has_pips = !pip_sources.is_empty();
    let has_overlays = !overlays.is_empty();
    let v_base_label = if !has_pips && !has_overlays {
        "vout"
    } else {
        "vbase"
    };
    let a_base_label = if audio_sources.is_empty() { "aout" } else { "abase" };

    let has_transitions = sources.len() >= 2
        && layout
            .clips
            .iter()
            .skip(1)
            .any(|slot| slot.xfade_name.is_some() && slot.transition_sec >= 0.05);

    if !has_transitions {
        let mut concat = Vec::with_capacity(sources.len());
        for index in 0..sources.len() {
            concat.push(format!("[v{index}][a{index}]"));
        }
        filters.push(format!(
            "{}concat=n={}:v=1:a=1[{v_base_label}][{a_base_label}]",
            concat.join(""),
            sources.len()
        ));
    } else {
        let mut cur_v = "v0".to_owned();
        let mut cur_a = "a0".to_owned();

        for idx in 1..sources.len() {
            let is_last = idx + 1 == sources.len();
            let out_v = if is_last {
                v_base_label.to_owned()
            } else {
                format!("vx{idx}")
            };
            let out_a = if is_last {
                a_base_label.to_owned()
            } else {
                format!("ax{idx}")
            };
            let slot = &layout.clips[idx];

            if let Some(xfade_name) = slot.xfade_name.filter(|_| slot.transition_sec >= 0.05) {
                let t_sec = slot.transition_sec;
                let offset = slot.start_sec;
                filters.push(format!(
                    "[{cur_v}][v{idx}]xfade=transition={xfade_name}:duration={t_sec:.3}:offset={offset:.3},settb=1/{fps}[{out_v}]"
                ));
                filters.push(format!(
                    "[{cur_a}][a{idx}]acrossfade=d={t_sec:.3}:c1=tri:c2=tri[{out_a}]"
                ));
            } else {
                filters.push(format!(
                    "[{cur_v}][v{idx}]concat=n=2:v=1:a=0,settb=1/{fps}[{out_v}]"
                ));
                filters.push(format!("[{cur_a}][a{idx}]concat=n=2:v=0:a=1[{out_a}]"));
            }
            cur_v = out_v;
            cur_a = out_a;
        }
    }

    // 2.5. V2 picture-in-picture / sticker overlay track (composited between main video and T1 subtitles)
    if has_pips {
        let pip_input_base = sources.len() + audio_sources.len();
        let mut cur_v = "vbase".to_owned();
        for (idx, (pip, _)) in pip_sources.iter().enumerate() {
            let next_v = if idx + 1 == pip_sources.len() {
                if has_overlays {
                    "vpips".to_owned()
                } else {
                    "vout".to_owned()
                }
            } else {
                format!("vp{idx}")
            };
            let (prep, composite) =
                compile_pip_stage(pip, pip_input_base + idx, idx, &cur_v, &next_v, width);
            filters.push(prep);
            filters.push(composite);
            cur_v = next_v;
        }
    }

    // 3. T1 subtitle & title overlay chain (via controlled UTF-8 textfile)
    if has_overlays {
        let mut cur_v = if has_pips {
            "vpips".to_owned()
        } else {
            "vbase".to_owned()
        };
        for (idx, spec) in overlays.iter().enumerate() {
            let next_v = if idx + 1 == overlays.len() {
                "vout".to_owned()
            } else {
                format!("vt{idx}")
            };
            let dt = compile_overlay_drawtext(spec, font_path);
            filters.push(format!("[{cur_v}]{dt}[{next_v}]"));
            cur_v = next_v;
        }
    }

    // 4. A1 BGM / voiceover audio track mixing
    if !audio_sources.is_empty() {
        let mut mix_inputs = vec!["[abase]".to_owned()];
        for (k, (audio, _)) in audio_sources.iter().enumerate() {
            let input_idx = sources.len() + k;
            let a_start = audio.in_ms as f64 / 1000.0;
            let a_end = audio.out_ms as f64 / 1000.0;
            let a_dur = (audio.out_ms.saturating_sub(audio.in_ms)) as f64 / 1000.0;
            let vol = audio.volume.clamp(0.0, 2.0);

            let mut chain = vec![
                format!("atrim=start={a_start:.3}:end={a_end:.3}"),
                "asetpts=PTS-STARTPTS".to_owned(),
                "aresample=48000".to_owned(),
                "aformat=sample_fmts=fltp:channel_layouts=stereo".to_owned(),
            ];
            if (vol - 1.0).abs() > 0.005 {
                chain.push(format!("volume={vol:.3}"));
            }
            if audio.fade_in_ms > 0 && a_dur > 0.02 {
                let fi = (audio.fade_in_ms as f64 / 1000.0).min(a_dur);
                chain.push(format!("afade=t=in:st=0:d={fi:.3}"));
            }
            if audio.fade_out_ms > 0 && a_dur > 0.02 {
                let fo = (audio.fade_out_ms as f64 / 1000.0).min(a_dur);
                let fo_st = (a_dur - fo).max(0.0);
                chain.push(format!("afade=t=out:st={fo_st:.3}:d={fo:.3}"));
            }
            if audio.start_ms > 0 {
                chain.push(format!("adelay={0}|{0}", audio.start_ms));
            }
            filters.push(format!("[{input_idx}:a:0]{}[bgm{k}]", chain.join(",")));
            mix_inputs.push(format!("[bgm{k}]"));
        }
        filters.push(format!(
            "{}amix=inputs={}:duration=first:dropout_transition=2:normalize=0[aout]",
            mix_inputs.join(""),
            mix_inputs.len()
        ));
    }

    filters.join(";")
}

fn read_limited<R: Read>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let remaining = limit.saturating_sub(captured.len());
                captured.extend_from_slice(&buffer[..read.min(remaining)]);
            }
        }
    }
    captured
}

fn format_tool_failure(status: ExitStatus, stderr: &[u8]) -> VideoServiceError {
    let code = status.code().unwrap_or(-1);
    let tail_slice = if stderr.len() > STDERR_TAIL_BYTES {
        &stderr[stderr.len() - STDERR_TAIL_BYTES..]
    } else {
        stderr
    };
    let tail = String::from_utf8_lossy(tail_slice)
        .trim()
        .replace(['\r', '\n'], " ");
    if tail.is_empty() {
        VideoServiceError::ToolFailed(format!("exit code {code}"))
    } else {
        VideoServiceError::ToolFailed(format!("exit code {code}: {tail}"))
    }
}

fn ken_burns_slug(motion: KenBurnsMotion) -> &'static str {
    match motion {
        KenBurnsMotion::None => "none",
        KenBurnsMotion::ZoomIn => "zoom-in",
        KenBurnsMotion::ZoomOut => "zoom-out",
        KenBurnsMotion::PanLeft => "pan-left",
        KenBurnsMotion::PanRight => "pan-right",
    }
}

/// Splits a concatenated MJPEG `image2pipe` byte stream into individual complete JPEG frames
/// bounded by SOI (`0xFF 0xD8`) and EOI (`0xFF 0xD9`), skipping length-prefixed marker segments
/// (e.g. EXIF/APP1 thumbnails) so embedded thumbnails cannot prematurely terminate a frame.
pub(crate) fn split_mjpeg_frames(stream: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let len = stream.len();
    let mut i = 0;

    while i + 1 < len {
        if stream[i] != 0xFF || stream[i + 1] != 0xD8 {
            i += 1;
            continue;
        }
        let start = i;
        let mut pos = start + 2;
        let mut frame_end: Option<usize> = None;
        let mut in_entropy_scan = false;
        let mut fallback_raw_scan = false;

        while pos + 1 < len {
            if in_entropy_scan {
                if stream[pos] != 0xFF {
                    pos += 1;
                    continue;
                }
                let mut m = pos + 1;
                while m < len && stream[m] == 0xFF {
                    m += 1;
                }
                if m >= len {
                    break;
                }
                let marker = stream[m];
                match marker {
                    0x00 | 0xD0..=0xD7 => {
                        pos = m + 1;
                    }
                    0xD9 => {
                        frame_end = Some(m + 1);
                        break;
                    }
                    _ => {
                        in_entropy_scan = false;
                        pos = m - 1;
                    }
                }
                continue;
            }

            if stream[pos] != 0xFF {
                fallback_raw_scan = true;
                break;
            }
            let mut m = pos + 1;
            while m < len && stream[m] == 0xFF {
                m += 1;
            }
            if m >= len {
                break;
            }
            let marker = stream[m];
            match marker {
                0xD9 => {
                    frame_end = Some(m + 1);
                    break;
                }
                0xD8 => {
                    i = m - 1;
                    frame_end = None;
                    fallback_raw_scan = false;
                    break;
                }
                0x00 | 0x01 | 0xD0..=0xD7 => {
                    pos = m + 1;
                }
                0xDA => {
                    if m + 2 >= len {
                        break;
                    }
                    let seg_len = u16::from_be_bytes([stream[m + 1], stream[m + 2]]) as usize;
                    if seg_len < 2 || m + 1 + seg_len > len {
                        fallback_raw_scan = true;
                        break;
                    }
                    pos = m + 1 + seg_len;
                    in_entropy_scan = true;
                }
                _ => {
                    if m + 2 >= len {
                        break;
                    }
                    let seg_len = u16::from_be_bytes([stream[m + 1], stream[m + 2]]) as usize;
                    if seg_len < 2 || m + 1 + seg_len > len {
                        fallback_raw_scan = true;
                        break;
                    }
                    pos = m + 1 + seg_len;
                }
            }
        }

        if fallback_raw_scan {
            let mut scan = start + 2;
            while scan + 1 < len {
                if stream[scan] == 0xFF && stream[scan + 1] == 0xD9 {
                    frame_end = Some(scan + 2);
                    break;
                }
                scan += 1;
            }
        }

        if let Some(end) = frame_end {
            frames.push(&stream[start..end]);
            i = end;
        } else if i == start {
            break;
        }
    }

    frames
}

fn run_tool(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
) -> Result<ProgramOutput, VideoServiceError> {
    run_tool_with_limit(program, args, timeout_ms, OUTPUT_CAPTURE_LIMIT)
}

fn run_tool_with_limit(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
    stdout_limit: usize,
) -> Result<ProgramOutput, VideoServiceError> {
    let output = run_process_with_limit(program, args, timeout_ms, stdout_limit)?;
    if !output.status.success() {
        return Err(format_tool_failure(output.status, &output.stderr));
    }
    Ok(output)
}

fn run_program(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
) -> Result<ProgramOutput, VideoServiceError> {
    run_process(program, args, timeout_ms)
}

fn run_process(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
) -> Result<ProgramOutput, VideoServiceError> {
    run_process_with_limit(program, args, timeout_ms, OUTPUT_CAPTURE_LIMIT)
}

fn run_process_with_limit(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
    stdout_limit: usize,
) -> Result<ProgramOutput, VideoServiceError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut command);
    let mut child: Child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            VideoServiceError::ToolUnavailable
        } else {
            VideoServiceError::Io(error)
        }
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or(VideoServiceError::ToolUnavailable)?;
    let stderr = child
        .stderr
        .take()
        .ok_or(VideoServiceError::ToolUnavailable)?;
    let stdout_reader = thread::spawn(move || read_limited(stdout, stdout_limit));
    let stderr_reader = thread::spawn(move || read_limited(stderr, OUTPUT_CAPTURE_LIMIT));
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(VideoServiceError::ToolTimeout);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(VideoServiceError::Io(error));
            }
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(ProgramOutput {
        status,
        stdout,
        stderr,
    })
}

fn run_ffmpeg_with_progress(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
    total_duration_ms: u64,
    mut on_progress: impl FnMut(u8),
) -> Result<(), VideoServiceError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_no_window(&mut command);
    let mut child: Child = command.spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            VideoServiceError::ToolUnavailable
        } else {
            VideoServiceError::Io(error)
        }
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or(VideoServiceError::ToolUnavailable)?;
    let stderr = child
        .stderr
        .take()
        .ok_or(VideoServiceError::ToolUnavailable)?;

    let (tx, rx) = std::sync::mpsc::channel::<u8>();
    let total_us = (total_duration_ms.max(1) as f64) * 1000.0;
    let stdout_reader = thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(raw) = line
                .strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="))
            {
                if let Ok(us) = raw.trim().parse::<i64>() {
                    if us >= 0 {
                        let ratio = (us as f64 / total_us).clamp(0.0, 1.0);
                        let pct = (5.0 + ratio * 90.0).round().clamp(5.0, 95.0) as u8;
                        let _ = tx.send(pct);
                    }
                }
            }
        }
    });
    let stderr_reader = thread::spawn(move || read_limited(stderr, OUTPUT_CAPTURE_LIMIT));
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);

    let status = loop {
        while let Ok(pct) = rx.try_recv() {
            on_progress(pct);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                if let Ok(pct) = rx.recv_timeout(Duration::from_millis(60)) {
                    on_progress(pct);
                }
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(VideoServiceError::ToolTimeout);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(VideoServiceError::Io(error));
            }
        }
    };
    let _ = stdout_reader.join();
    while let Ok(pct) = rx.try_recv() {
        on_progress(pct);
    }
    let stderr_bytes = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format_tool_failure(status, &stderr_bytes));
    }
    Ok(())
}

fn valid_video_thumbnail(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
        return false;
    }
    let mut reader =
        match image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format() {
            Ok(value) if value.format() == Some(image::ImageFormat::Jpeg) => value,
            _ => return false,
        };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(VIDEO_THUMBNAIL_EDGE);
    limits.max_image_height = Some(VIDEO_THUMBNAIL_EDGE);
    limits.max_alloc = Some(2 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
}

fn to_api_error(error: &VideoServiceError) -> ApiError {
    let (code, retryable, message): (ApiErrorCode, bool, String) = match error {
        VideoServiceError::ToolUnavailable => (
            ApiErrorCode::UnsupportedCapability,
            false,
            "FFmpeg or ffprobe is unavailable".into(),
        ),
        VideoServiceError::ToolTimeout => (
            ApiErrorCode::UpstreamError,
            true,
            "FFmpeg export timed out".into(),
        ),
        VideoServiceError::ToolFailed(detail) => (
            ApiErrorCode::UpstreamError,
            true,
            format!("FFmpeg export failed ({detail})"),
        ),
        VideoServiceError::EmptyOutput => (
            ApiErrorCode::UpstreamError,
            true,
            "FFmpeg could not export this project; verify codecs and available disk space".into(),
        ),
        VideoServiceError::InvalidMedia => (
            ApiErrorCode::InvalidRequest,
            false,
            "A project media file is missing or unreadable".into(),
        ),
        VideoServiceError::InvalidRequest(reason) => {
            (ApiErrorCode::InvalidRequest, false, reason.clone())
        }
        _ => (
            ApiErrorCode::InternalError,
            false,
            "Video export failed".into(),
        ),
    };
    ApiError {
        code,
        message,
        retryable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::io::Cursor;

    fn make_clip(name: &str, duration_ms: u64) -> VideoClip {
        VideoClip {
            id: Uuid::new_v4().to_string(),
            media_id: Uuid::new_v4().to_string(),
            name: name.into(),
            source_duration_ms: duration_ms,
            in_ms: 0,
            out_ms: duration_ms,
            kind: "video".into(),
            speed: 1.0,
            volume: 1.0,
            muted: false,
            effects: VideoEffect::default(),
            transition_in: None,
            ken_burns: KenBurnsMotion::None,
        }
    }

    fn synthetic_project() -> VideoProject {
        VideoProject {
            id: Uuid::new_v4().to_string(),
            name: "synthetic project".into(),
            zoom: 60.0,
            clips: vec![make_clip("fixture.mp4", 10_000)],
            pip_clips: Vec::new(),
            overlays: Vec::new(),
            audio_clips: Vec::new(),
            canvas: VideoCanvasSpec::default(),
            updated_at: Utc::now().to_rfc3339(),
            can_undo: false,
            can_redo: false,
            undo_count: 0,
            redo_count: 0,
        }
    }

    fn test_service() -> (VideoService, PathBuf) {
        let dir = std::env::temp_dir().join(format!("studio-video-test-{}", Uuid::new_v4()));
        let service = VideoService::open_at(
            &dir,
            VideoConfig {
                ffmpeg_program: None,
                ffprobe_program: None,
                max_media_bytes: 1024 * 1024,
                command_timeout_ms: 1000,
            },
        )
        .unwrap();
        (service, dir)
    }

    #[test]
    fn trim_split_and_reorder_use_synthetic_timeline_data() {
        let mut project = synthetic_project();
        let original_id = project.clips[0].id.clone();
        apply_edit_to_project(
            &mut project,
            VideoEdit::Trim {
                clip_id: original_id.clone(),
                start_ms: 1000,
                end_ms: 9000,
            },
        )
        .unwrap();
        apply_edit_to_project(
            &mut project,
            VideoEdit::Split {
                clip_id: original_id.clone(),
                at_ms: 3000,
            },
        )
        .unwrap();
        assert_eq!(project.clips.len(), 2);
        assert_eq!(project.clips[0].out_ms, 4000);
        assert_eq!(project.clips[1].in_ms, 4000);
        let suffix = project.clips[1].id.clone();
        apply_edit_to_project(
            &mut project,
            VideoEdit::Reorder {
                clip_id: suffix.clone(),
                to_index: 0,
            },
        )
        .unwrap();
        assert_eq!(project.clips[0].id, suffix);
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::Trim {
                    clip_id: original_id,
                    start_ms: 9001,
                    end_ms: 10_001,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn media_import_copies_bytes_and_discards_source_directories() {
        let (service, dir) = test_service();
        let media = service
            .import_media(
                r"C:\outside\scene.mp4",
                Cursor::new(b"synthetic-video".to_vec()),
            )
            .unwrap();
        let record = service.media_record(&media.media_id).unwrap();
        let stored = service.asset_path(&record).unwrap();
        let media_dir = dir.join("video").join("media").canonicalize().unwrap();
        assert!(stored.starts_with(&media_dir));
        assert_eq!(fs::read(stored).unwrap(), b"synthetic-video");
        assert_eq!(media.file_name, "scene.mp4");
        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn project_rows_reuse_studio_projects_table() {
        let (service, dir) = test_service();
        let project = service.create_project("draft").unwrap();
        assert_eq!(service.get_project(&project.id).unwrap().name, "draft");
        assert_eq!(service.list_projects().unwrap().len(), 1);
        assert!(service.delete_project(&project.id).unwrap());
        assert!(!service.delete_project(&project.id).unwrap());
        assert!(service.list_projects().unwrap().is_empty());
        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn v1_legacy_project_json_deserializes_with_safe_defaults() {
        let clip_id = Uuid::new_v4().to_string();
        let media_id = Uuid::new_v4().to_string();
        let legacy_json = format!(
            r#"{{"v":1,"zoom":75.0,"clips":[{{"id":"{clip_id}","mediaId":"{media_id}","name":"old.mp4","sourceDurationMs":6000,"inMs":500,"outMs":5500}}]}}"#
        );
        let project = decode_project(
            &Uuid::new_v4().to_string(),
            "legacy",
            &legacy_json,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        assert_eq!(project.clips.len(), 1);
        assert_eq!(project.clips[0].kind, "video");
        assert_eq!(project.clips[0].speed, 1.0);
        assert_eq!(project.clips[0].volume, 1.0);
        assert_eq!(project.clips[0].effects, VideoEffect::default());
        assert!(project.clips[0].transition_in.is_none());
        assert_eq!(project.clips[0].ken_burns, KenBurnsMotion::None);
        assert!(project.overlays.is_empty());
        assert!(project.audio_clips.is_empty());
        assert_eq!(project.canvas, VideoCanvasSpec::default());
    }

    #[test]
    fn new_video_edits_update_fx_transitions_overlays_audio_and_canvas() {
        let mut project = synthetic_project();
        let clip_id = project.clips[0].id.clone();

        // SetEffects clamps extreme values
        apply_edit_to_project(
            &mut project,
            VideoEdit::SetEffects {
                clip_id: clip_id.clone(),
                effects: VideoEffect {
                    preset: VideoFilterPreset::Moonlight,
                    brightness: 2.0,
                    contrast: 1.5,
                    saturation: 1.2,
                    blur: 3.0,
                    vignette: 0.4,
                    sharpen: 0.8,
                    flip_h: true,
                    flip_v: false,
                },
            },
        )
        .unwrap();
        assert_eq!(project.clips[0].effects.preset, VideoFilterPreset::Moonlight);
        assert_eq!(project.clips[0].effects.brightness, 1.0);

        // SetTransition / SetSpeed / SetVolume / SetKenBurns
        apply_edit_to_project(
            &mut project,
            VideoEdit::SetTransition {
                clip_id: clip_id.clone(),
                transition: Some(VideoTransition {
                    kind: VideoTransitionKind::Dissolve,
                    duration_ms: 600,
                }),
            },
        )
        .unwrap();
        assert_eq!(
            project.clips[0].transition_in.as_ref().unwrap().kind,
            VideoTransitionKind::Dissolve
        );

        apply_edit_to_project(
            &mut project,
            VideoEdit::SetSpeed {
                clip_id: clip_id.clone(),
                speed: 2.0,
            },
        )
        .unwrap();
        assert_eq!(project.clips[0].effective_duration_ms(), 5000);
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::SetSpeed {
                    clip_id: clip_id.clone(),
                    speed: 9.0,
                }
            )
            .is_err()
        );

        apply_edit_to_project(
            &mut project,
            VideoEdit::SetVolume {
                clip_id: clip_id.clone(),
                volume: 0.75,
            },
        )
        .unwrap();
        assert!((project.clips[0].volume - 0.75).abs() < 1e-6);

        apply_edit_to_project(
            &mut project,
            VideoEdit::SetKenBurns {
                clip_id: clip_id.clone(),
                motion: KenBurnsMotion::ZoomIn,
            },
        )
        .unwrap();
        assert_eq!(project.clips[0].ken_burns, KenBurnsMotion::ZoomIn);

        // SetClipDuration rejects non-image clip, succeeds on image clip
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::SetClipDuration {
                    clip_id: clip_id.clone(),
                    duration_ms: 3500,
                }
            )
            .is_err()
        );
        project.clips[0].kind = "image".into();
        apply_edit_to_project(
            &mut project,
            VideoEdit::SetClipDuration {
                clip_id: clip_id.clone(),
                duration_ms: 3500,
            },
        )
        .unwrap();
        assert_eq!(project.clips[0].out_ms, 3500);
        assert_eq!(project.clips[0].source_duration_ms, 3500);

        // Overlays add / update / reject invalid color / remove
        let ov_id = Uuid::new_v4().to_string();
        apply_edit_to_project(
            &mut project,
            VideoEdit::AddOverlay {
                overlay: VideoTextOverlay {
                    id: ov_id.clone(),
                    text: "月影清辉".into(),
                    start_ms: 500,
                    end_ms: 2500,
                    x_ratio: 0.5,
                    y_ratio: 0.84,
                    font_size: 48,
                    color: "#F4F2FF".into(),
                    bg_color: Some("#090C1C99".into()),
                    style: "subtitle".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(project.overlays.len(), 1);

        apply_edit_to_project(
            &mut project,
            VideoEdit::UpdateOverlay {
                overlay: VideoTextOverlay {
                    id: ov_id.clone(),
                    text: "星河入墨".into(),
                    start_ms: 600,
                    end_ms: 3000,
                    x_ratio: 0.5,
                    y_ratio: 0.5,
                    font_size: 64,
                    color: "#FFFFFF".into(),
                    bg_color: None,
                    style: "kinetic".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(project.overlays[0].text, "星河入墨");

        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::AddOverlay {
                    overlay: VideoTextOverlay {
                        id: "bad-color".into(),
                        text: "hack".into(),
                        start_ms: 0,
                        end_ms: 1000,
                        x_ratio: 0.5,
                        y_ratio: 0.5,
                        font_size: 32,
                        color: "white:box=1".into(),
                        bg_color: None,
                        style: "title".into(),
                    },
                }
            )
            .is_err()
        );

        apply_edit_to_project(
            &mut project,
            VideoEdit::RemoveOverlay {
                overlay_id: ov_id,
            },
        )
        .unwrap();
        assert!(project.overlays.is_empty());

        // Audio add / remove
        let audio_id = Uuid::new_v4().to_string();
        apply_edit_to_project(
            &mut project,
            VideoEdit::AddAudio {
                audio: VideoAudioClip {
                    id: audio_id.clone(),
                    media_id: Uuid::new_v4().to_string(),
                    name: "bgm.mp3".into(),
                    source_duration_ms: 30_000,
                    start_ms: 500,
                    in_ms: 0,
                    out_ms: 10_000,
                    volume: 0.6,
                    fade_in_ms: 500,
                    fade_out_ms: 800,
                },
            },
        )
        .unwrap();
        assert_eq!(project.audio_clips.len(), 1);
        apply_edit_to_project(&mut project, VideoEdit::RemoveAudio { audio_id }).unwrap();
        assert!(project.audio_clips.is_empty());

        // CanvasSpec
        apply_edit_to_project(
            &mut project,
            VideoEdit::SetCanvasSpec {
                spec: VideoCanvasSpec {
                    width: 1080,
                    height: 1920,
                    fps: 60,
                },
            },
        )
        .unwrap();
        assert_eq!(project.canvas.width, 1080);
        assert_eq!(project.canvas.height, 1920);
        assert_eq!(project.canvas.fps, 60);
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::SetCanvasSpec {
                    spec: VideoCanvasSpec {
                        width: 721,
                        height: 1280,
                        fps: 30,
                    },
                }
            )
            .is_err()
        );
    }

    #[test]
    fn register_image_asset_attaches_clip_and_extracts_preview_frame() {
        let (service, dir) = test_service();
        let src_png = dir.join("cover.png");
        let img = RgbaImage::from_pixel(320, 180, Rgba([99, 102, 241, 255]));
        img.save(&src_png).unwrap();

        let asset = service.register_image_asset(&src_png, "cover").unwrap();
        assert_eq!(asset.media_type, "image/png");
        assert_eq!(asset.width, Some(320));
        assert_eq!(asset.height, Some(180));

        let project = service.create_project("Slideshow").unwrap();
        let project = service
            .attach_image_clip(&project.id, &asset.media_id, 3000, KenBurnsMotion::ZoomIn)
            .unwrap();
        assert_eq!(project.clips.len(), 1);
        assert_eq!(project.clips[0].kind, "image");
        assert_eq!(project.clips[0].ken_burns, KenBurnsMotion::ZoomIn);

        let frame = service.extract_project_frame(&project.id, 1200, 160).unwrap();
        assert!(frame.len() > 100);
        let decoded = image::load_from_memory(&frame).unwrap();
        assert_eq!(decoded.dimensions(), (160, 90));

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn filters_are_built_from_validated_numeric_timing_not_shell_text() {
        let mut clip = make_clip("fixture.mp4", 5000);
        clip.in_ms = 1000;
        clip.out_ms = 4000;
        let sources = vec![(
            clip,
            PathBuf::from(r"C:\app data\video\media\safe.mp4"),
            MediaProbe {
                duration_ms: 5000,
                width: 1280,
                height: 720,
                has_audio: false,
            },
        )];
        let filter = build_filter_graph(&sources, 1280, 720);
        assert!(filter.contains("trim=start=1.000:end=4.000"));
        assert!(filter.contains("anullsrc="));
        assert!(!filter.contains("app data"));
    }

    #[test]
    fn multitrack_filter_compiles_fx_speed_xfade_safe_overlays_and_bgm() {
        let mut c1 = make_clip("clip1.mp4", 4000);
        c1.speed = 2.0;
        c1.volume = 0.8;
        c1.effects = VideoEffect {
            preset: VideoFilterPreset::Cyber,
            brightness: 0.05,
            contrast: 1.15,
            saturation: 1.3,
            blur: 1.5,
            vignette: 0.5,
            sharpen: 0.6,
            flip_h: true,
            flip_v: false,
        };

        let mut c2 = make_clip("img2.png", 3000);
        c2.kind = "image".into();
        c2.ken_burns = KenBurnsMotion::ZoomIn;
        c2.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::Dissolve,
            duration_ms: 500,
        });

        let mut c3 = make_clip("clip3.mp4", 2000);
        c3.speed = 0.25;
        c3.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::WipeLeft,
            duration_ms: 600,
        });

        let sources = vec![
            (
                c1,
                PathBuf::from("c1.mp4"),
                MediaProbe {
                    duration_ms: 4000,
                    width: 1280,
                    height: 720,
                    has_audio: true,
                },
            ),
            (
                c2,
                PathBuf::from("img2.png"),
                MediaProbe {
                    duration_ms: 3000,
                    width: 1280,
                    height: 720,
                    has_audio: false,
                },
            ),
            (
                c3,
                PathBuf::from("c3.mp4"),
                MediaProbe {
                    duration_ms: 2000,
                    width: 1280,
                    height: 720,
                    has_audio: true,
                },
            ),
        ];

        let overlays = vec![OverlayRenderSpec {
            overlay: VideoTextOverlay {
                id: "ov-1".into(),
                text: "恶意注入';[vout]format=gray;".into(),
                start_ms: 500,
                end_ms: 2500,
                x_ratio: 0.5,
                y_ratio: 0.84,
                font_size: 44,
                color: "#F4F2FF".into(),
                bg_color: Some("#090C1CAA".into()),
                style: "kinetic".into(),
            },
            text_file: PathBuf::from(r"\\?\D:\exports\overlay_0.txt"),
        }];

        let audio_sources = vec![(
            VideoAudioClip {
                id: "bgm-1".into(),
                media_id: Uuid::new_v4().to_string(),
                name: "bgm.mp3".into(),
                source_duration_ms: 20_000,
                start_ms: 250,
                in_ms: 1000,
                out_ms: 8000,
                volume: 0.45,
                fade_in_ms: 500,
                fade_out_ms: 700,
            },
            PathBuf::from("bgm.mp3"),
        )];

        let graph = build_multitrack_filter_graph(
            &sources,
            &overlays,
            &audio_sources,
            1280,
            720,
            30,
            Some(Path::new(r"C:\Windows\Fonts\msyh.ttc")),
        );

        // Effects & speed & Ken Burns
        assert!(graph.contains("setpts=PTS/2.0000"));
        assert!(graph.contains("atempo=2.0000"));
        assert!(graph.contains("atempo=0.5000,atempo=0.5000"));
        assert!(graph.contains("gblur=sigma=1.50"));
        assert!(graph.contains("unsharp=5:5:0.60:5:5:0.0"));
        assert!(graph.contains("vignette=angle="));
        assert!(graph.contains("hflip"));
        assert!(graph.contains("zoompan=z='1+0.18*on/"));

        // Accurate xfade offsets: c1 eff = 2.0s, c2 eff = 3.0s with 0.5s dissolve => offset1 = 1.500, acc = 4.500
        // c3 eff = 8.0s with 0.6s wipeleft => offset2 = 3.900
        assert!(graph.contains("xfade=transition=dissolve:duration=0.500:offset=1.500"));
        assert!(graph.contains("acrossfade=d=0.500:c1=tri:c2=tri"));
        assert!(graph.contains("xfade=transition=wipeleft:duration=0.600:offset=3.900"));

        // Safe drawtext via textfile (raw text must NEVER appear in filter string)
        assert!(graph.contains("drawtext="));
        assert!(graph.contains(r"textfile='D\:/exports/overlay_0.txt'"));
        assert!(graph.contains(r"fontfile='C\:/Windows/Fonts/msyh.ttc'"));
        assert!(!graph.contains("恶意注入"));
        assert!(!graph.contains("format=gray"));
        assert!(!graph.contains(r"\\?\"));

        // BGM track mixing
        assert!(graph.contains("[3:a:0]atrim=start=1.000:end=8.000"));
        assert!(graph.contains("volume=0.450"));
        assert!(graph.contains("afade=t=in:st=0:d=0.500"));
        assert!(graph.contains("afade=t=out:st=6.300:d=0.700"));
        assert!(graph.contains("adelay=250|250"));
        assert!(graph.contains("amix=inputs=2:duration=first:dropout_transition=2:normalize=0[aout]"));
    }

    #[test]
    fn export_progress_column_migrates_and_updates_job_progress() {
        let dir = std::env::temp_dir().join(format!("studio-video-mig-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        // Pre-create a legacy video_export_jobs table without progress_percent
        {
            let db = Connection::open(dir.join("studio.sqlite3")).unwrap();
            db.execute_batch(
                r#"CREATE TABLE video_export_jobs (
                     id TEXT PRIMARY KEY NOT NULL,
                     request_id TEXT NOT NULL UNIQUE,
                     project_id TEXT NOT NULL,
                     format TEXT NOT NULL,
                     state TEXT NOT NULL,
                     receipt_json TEXT NOT NULL,
                     created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL
                   );"#,
            )
            .unwrap();
        }
        let service = VideoService::open_at(&dir, VideoConfig::default()).unwrap();
        let project = service.create_project("Progress").unwrap();
        let mut proj = project;
        proj.clips.push(make_clip("fake.mp4", 4000));
        service.save_project(&mut proj).unwrap();

        let (receipt, created) = service
            .enqueue_export(Uuid::new_v4(), &proj.id, "mp4")
            .unwrap();
        assert!(created);
        let _ = service.claim_export_job(receipt.job_id).unwrap().unwrap();
        service.update_export_progress(receipt.job_id, 65).unwrap();

        let stored_pct: i64 = service
            .db()
            .unwrap()
            .query_row(
                "SELECT progress_percent FROM video_export_jobs WHERE id=?1",
                [receipt.job_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_pct, 65);
        assert_eq!(
            service
                .get_export_job(receipt.job_id)
                .unwrap()
                .unwrap()
                .progress_percent,
            Some(65)
        );

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn split_mjpeg_frames_parses_real_jpegs_exif_thumbnails_and_truncations() {
        // 1. Minimal synthetic frames with trailing truncated fragment
        let synthetic = vec![
            0x00, 0x11, // leading noise
            0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9, // frame 1
            0xFF, 0xD8, 0xAA, 0xBB, 0xCC, 0xFF, 0xD9, // frame 2
            0xFF, 0xD8, 0x99, 0x88, // truncated trailing frame (must be dropped)
        ];
        let parts = split_mjpeg_frames(&synthetic);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], &[0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9]);
        assert_eq!(parts[1], &[0xFF, 0xD8, 0xAA, 0xBB, 0xCC, 0xFF, 0xD9]);

        // 2. Real JPEG frames concatenated into one MJPEG pipe stream, including an APP1 segment
        //    carrying an embedded SOI..EOI thumbnail that must NOT split the outer frame.
        let encode_jpeg = |rgb: [u8; 3]| -> Vec<u8> {
            let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                32,
                24,
                image::Rgb(rgb),
            ));
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        let mut frame_a = encode_jpeg([220, 40, 40]);
        let frame_b = encode_jpeg([40, 120, 230]);

        // Inject synthetic APP1 segment right after SOI containing fake nested SOI..EOI bytes
        let fake_exif_payload = [0x45, 0x78, 0x69, 0x66, 0xFF, 0xD8, 0x12, 0x34, 0xFF, 0xD9];
        let seg_len = (fake_exif_payload.len() + 2) as u16;
        let mut app1 = vec![0xFF, 0xE1];
        app1.extend_from_slice(&seg_len.to_be_bytes());
        app1.extend_from_slice(&fake_exif_payload);
        let mut frame_a_with_exif = Vec::with_capacity(frame_a.len() + app1.len());
        frame_a_with_exif.extend_from_slice(&frame_a[..2]);
        frame_a_with_exif.extend_from_slice(&app1);
        frame_a_with_exif.extend_from_slice(&frame_a[2..]);
        frame_a = frame_a_with_exif;

        let mut pipe = Vec::with_capacity(frame_a.len() + frame_b.len());
        pipe.extend_from_slice(&frame_a);
        pipe.extend_from_slice(&frame_b);

        let split = split_mjpeg_frames(&pipe);
        assert_eq!(split.len(), 2);
        assert_eq!(split[0], frame_a.as_slice());
        assert_eq!(split[1], frame_b.as_slice());
        assert_eq!(
            image::load_from_memory(split[0]).unwrap().dimensions(),
            (32, 24)
        );
        assert_eq!(
            image::load_from_memory(split[1]).unwrap().dimensions(),
            (32, 24)
        );
    }

    #[test]
    fn preview_strip_serves_image_clips_without_ffmpeg_and_caches_in_memory() {
        let dir = std::env::temp_dir().join(format!("studio-strip-test-{}", Uuid::new_v4()));
        // Point ffmpeg to a nonexistent binary to prove image strips never invoke FFmpeg
        // and hardware_info degrades cleanly to libx264.
        let service = VideoService::open_at(
            &dir,
            VideoConfig {
                ffmpeg_program: Some(dir.join("__missing_ffmpeg__")),
                ffprobe_program: Some(dir.join("__missing_ffprobe__")),
                max_media_bytes: 1024 * 1024,
                command_timeout_ms: 1000,
            },
        )
        .unwrap();

        let hw = service.hardware_info();
        assert_eq!(hw.active_encoder, "libx264");
        assert!(!hw.hardware_accelerated);

        let src_png = dir.join("slide.png");
        RgbaImage::from_pixel(320, 180, Rgba([64, 180, 255, 255]))
            .save(&src_png)
            .unwrap();
        let asset = service.register_image_asset(&src_png, "slide").unwrap();
        let project = service.create_project("Image Strip").unwrap();
        let project = service
            .attach_image_clip(&project.id, &asset.media_id, 2500, KenBurnsMotion::PanRight)
            .unwrap();

        // Clamping check: fps=1 -> 4, edge=100 -> 240, max_frames=5 -> 16
        let strip1 = service
            .extract_project_preview_strip(&project.id, 1, 100, 5)
            .unwrap();
        assert_eq!(strip1.project_id, project.id);
        assert_eq!(strip1.total_duration_ms, 2500);
        assert_eq!(strip1.fps, 4);
        assert_eq!(strip1.edge, 240);
        assert!(strip1.frames.is_empty());
        assert_eq!(strip1.image_clips.len(), 1);
        assert_eq!(strip1.image_clips[0].start_ms, 0);
        assert_eq!(strip1.image_clips[0].duration_ms, 2500);
        assert_eq!(strip1.image_clips[0].ken_burns, "pan-right");
        let decoded_bytes = BASE64.decode(&strip1.image_clips[0].jpeg_base64).unwrap();
        assert!(image::load_from_memory(&decoded_bytes).is_ok());

        // Second call hits in-memory cache and returns identical payload
        let strip2 = service
            .extract_project_preview_strip(&project.id, 1, 100, 5)
            .unwrap();
        assert_eq!(strip2, strip1);

        // Verify camelCase serialization contract
        let json = serde_json::to_value(&strip1).unwrap();
        assert_eq!(json["projectId"], project.id);
        assert_eq!(json["totalDurationMs"], 2500);
        assert_eq!(json["imageClips"][0]["kenBurns"], "pan-right");
        assert!(json["imageClips"][0]["jpegBase64"].is_string());

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn three_short_clips_consecutive_xfade_never_penetrates_and_matches_layout() {
        // Case A: 3 段各 400ms 短片连续 500ms 转场，第 3 段受 prev_avail 钳制不穿透
        let c1 = make_clip("short1.mp4", 400);
        let mut c2 = make_clip("short2.mp4", 400);
        c2.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::Dissolve,
            duration_ms: 500,
        });
        let mut c3 = make_clip("short3.mp4", 400);
        c3.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::WipeLeft,
            duration_ms: 500,
        });

        let clips = vec![c1.clone(), c2.clone(), c3.clone()];
        let layout = compute_timeline_layout(&clips, 30);
        assert_eq!(layout.clips.len(), 3);
        assert_eq!(layout.clips[0].start_ms, 0);
        assert_eq!(layout.clips[0].end_ms, 400);
        assert_eq!(layout.clips[0].effective_transition_ms, 0);

        // 段 1: prev_avail = 0.400 -> t1 = 0.400 * 0.45 = 0.180s, offset1 = 0.220s, end1 = 0.620s
        assert_eq!(layout.clips[1].effective_transition_ms, 180);
        assert_eq!(layout.clips[1].start_ms, 220);
        assert_eq!(layout.clips[1].end_ms, 620);

        // 段 2: prev_avail = 0.400 - 0.180 = 0.220 -> t2 = 0.220 * 0.45 = 0.099s, offset2 = 0.521s
        assert_eq!(layout.clips[2].effective_transition_ms, 99);
        assert_eq!(layout.clips[2].start_ms, 521);
        assert_eq!(layout.clips[2].end_ms, 921);
        assert_eq!(layout.total_ms, 921);

        let offset1 = layout.clips[1].start_sec;
        let offset2 = layout.clips[2].start_sec;
        assert!(offset2 >= offset1, "offset2 ({offset2}) must be >= offset1 ({offset1})");
        assert!(
            offset2 >= offset1 + layout.clips[1].transition_sec,
            "second xfade must start after first xfade ends"
        );
        assert!(
            layout.clips[2].transition_sec <= (layout.clips[1].eff_dur_sec - layout.clips[1].transition_sec) * 0.45 + 1e-9
        );

        let probe = MediaProbe {
            duration_ms: 400,
            width: 1280,
            height: 720,
            has_audio: true,
        };
        let sources = vec![
            (c1, PathBuf::from("s1.mp4"), probe.clone()),
            (c2, PathBuf::from("s2.mp4"), probe.clone()),
            (c3, PathBuf::from("s3.mp4"), probe),
        ];
        assert_eq!(estimate_timeline_duration_ms(&sources, 30), layout.total_ms);
        let graph = build_multitrack_filter_graph(&sources, &[], &[], 1280, 720, 30, None);
        assert!(graph.contains("xfade=transition=dissolve:duration=0.180:offset=0.220"));
        assert!(graph.contains("xfade=transition=wipeleft:duration=0.099:offset=0.521"));

        // locate_clip_at_timeline_ms 与布局一致
        let (located_mid, _) = locate_clip_at_timeline_ms(&clips, 30, 500);
        assert_eq!(located_mid.id, clips[1].id);
        let (located_tail, _) = locate_clip_at_timeline_ms(&clips, 30, 700);
        assert_eq!(located_tail.id, clips[2].id);

        // Case B: 3 段极短片（各 200ms @ 30fps），第 3 段余量扣除 2 帧后不足 0.05s 自动退化为硬切
        let s1 = make_clip("tiny1.mp4", 200);
        let mut s2 = make_clip("tiny2.mp4", 200);
        s2.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::Fade,
            duration_ms: 500,
        });
        let mut s3 = make_clip("tiny3.mp4", 200);
        s3.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::Fade,
            duration_ms: 500,
        });
        let tiny_clips = vec![s1.clone(), s2.clone(), s3.clone()];
        let tiny_layout = compute_timeline_layout(&tiny_clips, 30);
        assert_eq!(tiny_layout.clips[1].effective_transition_ms, 90);
        assert_eq!(tiny_layout.clips[2].effective_transition_ms, 0);
        assert!(tiny_layout.clips[2].xfade_name.is_none());
        let tiny_probe = MediaProbe {
            duration_ms: 200,
            width: 640,
            height: 360,
            has_audio: false,
        };
        let tiny_sources = vec![
            (s1, PathBuf::from("t1.mp4"), tiny_probe.clone()),
            (s2, PathBuf::from("t2.mp4"), tiny_probe.clone()),
            (s3, PathBuf::from("t3.mp4"), tiny_probe),
        ];
        let tiny_graph =
            build_multitrack_filter_graph(&tiny_sources, &[], &[], 640, 360, 30, None);
        assert!(tiny_graph.contains("xfade=transition=fadeblack:duration=0.090:offset=0.110"));
        assert!(tiny_graph.contains("[vx1][v2]concat=n=2:v=1:a=0,settb=1/30[vout]"));
    }

    #[test]
    fn chinese_80_char_project_clip_and_filename_are_accepted() {
        let (service, dir) = test_service();
        let title_80 = "月".repeat(80); // 80 chars = 240 UTF-8 bytes (> 200 bytes)
        let created = service
            .create_project(&title_80)
            .expect("80 个汉字的工程名应合法通过");
        assert_eq!(created.name, title_80);

        let title_200 = "墨".repeat(200);
        assert!(validate_project_name(&title_200).is_ok());
        let title_201 = "墨".repeat(201);
        assert!(validate_project_name(&title_201).is_err());
        assert!(validate_project_name("   ").is_err());

        let fname_80 = format!("{}.mp4", "影".repeat(80));
        let (clean, ext, mime) =
            validate_video_filename(&fname_80).expect("80 汉字素材文件名应合法通过");
        assert_eq!(clean, fname_80);
        assert_eq!(ext, "mp4");
        assert_eq!(mime, "video/mp4");

        let clip_80 = make_clip(&fname_80, 3000);
        assert!(validate_clip(&clip_80).is_ok());
        let clip_201 = make_clip(&"片".repeat(201), 3000);
        assert!(validate_clip(&clip_201).is_err());

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn audio_filter_pads_short_tracks_and_normalizes_silent_anullsrc() {
        let c1 = make_clip("voiced.mp4", 2000);
        let mut c2 = make_clip("silent.mp4", 20);
        c2.in_ms = 0;
        c2.out_ms = 20;

        let sources = vec![
            (
                c1,
                PathBuf::from("voiced.mp4"),
                MediaProbe {
                    duration_ms: 2000,
                    width: 1280,
                    height: 720,
                    has_audio: true,
                },
            ),
            (
                c2,
                PathBuf::from("silent.mp4"),
                MediaProbe {
                    duration_ms: 20,
                    width: 1280,
                    height: 720,
                    has_audio: false,
                },
            ),
        ];

        let graph = build_multitrack_filter_graph(&sources, &[], &[], 1280, 720, 30, None);
        assert!(
            graph.contains(
                "aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,apad=whole_dur=2.000,atrim=0:2.000,asetpts=PTS-STARTPTS[a0]"
            ),
            "带音轨片段必须追加 apad/atrim/asetpts：{graph}"
        );
        assert!(
            graph.contains(
                "anullsrc=channel_layout=stereo:sample_rate=48000:d=0.040,aformat=sample_fmts=fltp:channel_layouts=stereo[a1]"
            ),
            "静音片段必须统一 fltp/stereo 且最短 0.040s：{graph}"
        );
    }

    #[test]
    fn undo_and_redo_basic_round_trip_persists_and_updates_counts() {
        let (service, dir) = test_service();
        let src_png = dir.join("scene.png");
        RgbaImage::from_pixel(160, 90, Rgba([40, 120, 220, 255]))
            .save(&src_png)
            .unwrap();
        let asset = service.register_image_asset(&src_png, "scene").unwrap();

        let created = service.create_project("Undo Demo").unwrap();
        assert!(!created.can_undo);
        assert!(!created.can_redo);
        assert_eq!(created.undo_count, 0);
        assert_eq!(created.redo_count, 0);

        // Step 1: attach_image_clip
        let p1 = service
            .attach_image_clip(&created.id, &asset.media_id, 3000, KenBurnsMotion::ZoomIn)
            .unwrap();
        assert_eq!(p1.clips.len(), 1);
        assert!(p1.can_undo);
        assert!(!p1.can_redo);
        assert_eq!(p1.undo_count, 1);
        assert_eq!(p1.redo_count, 0);

        // Step 2: zoom edit
        let p2 = service
            .edit_project(&created.id, VideoEdit::Zoom { scale: 120.0 })
            .unwrap();
        assert_eq!(p2.zoom, 120.0);
        assert_eq!(p2.undo_count, 2);
        assert_eq!(p2.redo_count, 0);

        // Step 3: add overlay
        let ov_id = Uuid::new_v4().to_string();
        let p3 = service
            .edit_project(
                &created.id,
                VideoEdit::AddOverlay {
                    overlay: VideoTextOverlay {
                        id: ov_id.clone(),
                        text: "第一幕".into(),
                        start_ms: 0,
                        end_ms: 1500,
                        x_ratio: 0.5,
                        y_ratio: 0.84,
                        font_size: 44,
                        color: "#FFFFFF".into(),
                        bg_color: None,
                        style: "subtitle".into(),
                    },
                },
            )
            .unwrap();
        assert_eq!(p3.overlays.len(), 1);
        assert_eq!(p3.undo_count, 3);
        assert_eq!(p3.redo_count, 0);

        // get_project and list_projects reflect live history counts
        let fetched = service.get_project(&created.id).unwrap();
        assert!(fetched.can_undo);
        assert!(!fetched.can_redo);
        assert_eq!(fetched.undo_count, 3);
        assert_eq!(fetched.redo_count, 0);
        let listed = service.list_projects().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].undo_count, 3);
        assert_eq!(listed[0].redo_count, 0);

        // Undo 3 -> 2 (removes overlay)
        let u1 = service.undo_project(&created.id).unwrap();
        assert!(u1.overlays.is_empty());
        assert_eq!(u1.zoom, 120.0);
        assert_eq!(u1.clips.len(), 1);
        assert!(u1.can_undo);
        assert!(u1.can_redo);
        assert_eq!(u1.undo_count, 2);
        assert_eq!(u1.redo_count, 1);

        // Undo 2 -> 1 (restores zoom 60.0)
        let u2 = service.undo_project(&created.id).unwrap();
        assert_eq!(u2.zoom, 60.0);
        assert_eq!(u2.clips.len(), 1);
        assert_eq!(u2.undo_count, 1);
        assert_eq!(u2.redo_count, 2);

        // Undo 1 -> 0 (removes attached clip)
        let u3 = service.undo_project(&created.id).unwrap();
        assert!(u3.clips.is_empty());
        assert!(!u3.can_undo);
        assert!(u3.can_redo);
        assert_eq!(u3.undo_count, 0);
        assert_eq!(u3.redo_count, 3);

        // Persisted state matches undone state in DB
        let persisted = service.get_project(&created.id).unwrap();
        assert!(persisted.clips.is_empty());
        assert_eq!(persisted.zoom, 60.0);

        // Redo back to step 3
        let r1 = service.redo_project(&created.id).unwrap();
        assert_eq!(r1.clips.len(), 1);
        assert_eq!(r1.undo_count, 1);
        assert_eq!(r1.redo_count, 2);

        let r2 = service.redo_project(&created.id).unwrap();
        assert_eq!(r2.zoom, 120.0);
        assert_eq!(r2.undo_count, 2);
        assert_eq!(r2.redo_count, 1);

        let r3 = service.redo_project(&created.id).unwrap();
        assert_eq!(r3.overlays.len(), 1);
        assert_eq!(r3.overlays[0].id, ov_id);
        assert!(r3.can_undo);
        assert!(!r3.can_redo);
        assert_eq!(r3.undo_count, 3);
        assert_eq!(r3.redo_count, 0);

        // Deleting project clears its history bucket cleanly
        assert!(service.delete_project(&created.id).unwrap());
        assert!(!service.history().unwrap().contains_key(&created.id));

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn undo_history_caps_at_40_steps_and_evicts_oldest() {
        let (service, dir) = test_service();
        let created = service.create_project("Cap 40").unwrap();

        let mut latest = created.clone();
        for step in 1..=45_u32 {
            latest = service
                .edit_project(
                    &created.id,
                    VideoEdit::Zoom {
                        scale: 100.0 + step as f32,
                    },
                )
                .unwrap();
        }
        assert_eq!(latest.zoom, 145.0);
        assert!(latest.can_undo);
        assert!(!latest.can_redo);
        assert_eq!(latest.undo_count, MAX_UNDO_STEPS);
        assert_eq!(latest.redo_count, 0);

        let mut current = latest;
        for idx in 1..=MAX_UNDO_STEPS {
            current = service.undo_project(&created.id).unwrap();
            assert_eq!(current.undo_count, MAX_UNDO_STEPS - idx);
            assert_eq!(current.redo_count, idx);
        }
        // After 40 undos from step 45, state stops at step 5 (zoom=105.0); oldest 5 snapshots were evicted
        assert_eq!(current.zoom, 105.0);
        assert!(!current.can_undo);
        assert!(current.can_redo);
        assert_eq!(current.undo_count, 0);
        assert_eq!(current.redo_count, MAX_UNDO_STEPS);

        let err = service.undo_project(&created.id).unwrap_err();
        assert!(
            matches!(err, VideoServiceError::InvalidRequest(ref msg) if msg == "当前没有可撤回的编辑记录"),
            "unexpected error: {err:?}"
        );

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn new_edit_after_undo_clears_redo_and_failed_edit_preserves_history() {
        let (service, dir) = test_service();
        let created = service.create_project("Branch Edit").unwrap();

        for scale in [80.0, 100.0, 140.0] {
            service
                .edit_project(&created.id, VideoEdit::Zoom { scale })
                .unwrap();
        }
        let u1 = service.undo_project(&created.id).unwrap();
        assert_eq!(u1.zoom, 100.0);
        let u2 = service.undo_project(&created.id).unwrap();
        assert_eq!(u2.zoom, 80.0);
        assert_eq!(u2.undo_count, 1);
        assert_eq!(u2.redo_count, 2);

        // Invalid edit must fail without mutating undo/redo stacks
        assert!(
            service
                .edit_project(&created.id, VideoEdit::Zoom { scale: 999.0 })
                .is_err()
        );
        let after_fail = service.get_project(&created.id).unwrap();
        assert_eq!(after_fail.zoom, 80.0);
        assert_eq!(after_fail.undo_count, 1);
        assert_eq!(after_fail.redo_count, 2);

        // Valid new edit pushes current state to undo and clears redo stack
        let branched = service
            .edit_project(&created.id, VideoEdit::Zoom { scale: 180.0 })
            .unwrap();
        assert_eq!(branched.zoom, 180.0);
        assert!(branched.can_undo);
        assert!(!branched.can_redo);
        assert_eq!(branched.undo_count, 2);
        assert_eq!(branched.redo_count, 0);

        let redo_err = service.redo_project(&created.id).unwrap_err();
        assert!(
            matches!(redo_err, VideoServiceError::InvalidRequest(ref msg) if msg == "当前没有可恢复的编辑记录"),
            "unexpected error: {redo_err:?}"
        );

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn undo_and_redo_without_history_return_clear_errors_and_reset_after_reopen() {
        let (service, dir) = test_service();
        let created = service.create_project("Empty History").unwrap();

        let undo_err = service.undo_project(&created.id).unwrap_err();
        assert!(
            matches!(undo_err, VideoServiceError::InvalidRequest(ref msg) if msg == "当前没有可撤回的编辑记录"),
            "unexpected error: {undo_err:?}"
        );
        let redo_err = service.redo_project(&created.id).unwrap_err();
        assert!(
            matches!(redo_err, VideoServiceError::InvalidRequest(ref msg) if msg == "当前没有可恢复的编辑记录"),
            "unexpected error: {redo_err:?}"
        );
        assert!(matches!(
            service.undo_project(&Uuid::new_v4().to_string()),
            Err(VideoServiceError::ProjectNotFound)
        ));
        assert!(matches!(
            service.redo_project(&Uuid::new_v4().to_string()),
            Err(VideoServiceError::ProjectNotFound)
        ));

        // Perform an edit, then reopen service to simulate restart: edits persist, history resets cleanly
        let edited = service
            .edit_project(&created.id, VideoEdit::Zoom { scale: 95.0 })
            .unwrap();
        assert_eq!(edited.undo_count, 1);
        drop(service);

        let reopened = VideoService::open_at(&dir, VideoConfig::default()).unwrap();
        let loaded = reopened.get_project(&created.id).unwrap();
        assert_eq!(loaded.zoom, 95.0);
        assert!(!loaded.can_undo);
        assert!(!loaded.can_redo);
        assert_eq!(loaded.undo_count, 0);
        assert_eq!(loaded.redo_count, 0);
        assert!(reopened.undo_project(&created.id).is_err());

        drop(reopened);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicate_clip_inserts_clone_right_after_original_with_new_id() {
        let mut project = synthetic_project();
        project.clips[0].in_ms = 1000;
        project.clips[0].out_ms = 5000;
        project.clips[0].speed = 2.0;
        project.clips[0].volume = 0.7;
        project.clips[0].muted = true;
        project.clips[0].effects.preset = VideoFilterPreset::Cinematic;
        let tail = make_clip("tail.mp4", 3000);
        let tail_id = tail.id.clone();
        project.clips.push(tail);

        let orig_id = project.clips[0].id.clone();
        let before_total = compute_timeline_layout(&project.clips, project.canvas.fps).total_ms;
        assert_eq!(before_total, 5000); // 4000/2 + 3000

        // Verify both camelCase and snake_case JSON deserialization
        let edit_camel: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "duplicate_clip",
            "clipId": orig_id
        }))
        .unwrap();
        let _edit_snake: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "duplicate_clip",
            "clip_id": orig_id
        }))
        .unwrap();

        apply_edit_to_project(&mut project, edit_camel).unwrap();
        assert_eq!(project.clips.len(), 3);
        assert_eq!(project.clips[0].id, orig_id);
        assert_ne!(project.clips[1].id, orig_id);
        assert!(Uuid::parse_str(&project.clips[1].id).is_ok());
        assert_eq!(project.clips[2].id, tail_id);

        // Clone preserves clip media and editing attributes
        assert_eq!(project.clips[1].media_id, project.clips[0].media_id);
        assert_eq!(project.clips[1].in_ms, 1000);
        assert_eq!(project.clips[1].out_ms, 5000);
        assert_eq!(project.clips[1].speed, 2.0);
        assert!((project.clips[1].volume - 0.7).abs() < 1e-6);
        assert!(project.clips[1].muted);
        assert_eq!(project.clips[1].effects, project.clips[0].effects);

        // Timeline duration reflects the duplicated clip
        let after_total = compute_timeline_layout(&project.clips, project.canvas.fps).total_ms;
        assert_eq!(after_total, 7000); // 2000 + 2000 + 3000

        // Missing clip id returns ProjectNotFound
        assert!(matches!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::DuplicateClip {
                    clip_id: Uuid::new_v4().to_string(),
                }
            ),
            Err(VideoServiceError::ProjectNotFound)
        ));
    }

    #[test]
    fn set_clip_mute_updates_clip_and_skips_source_audio_in_filter_graph() {
        let mut project = synthetic_project();
        let clip_id = project.clips[0].id.clone();
        project.clips[0].volume = 0.65;
        assert!(!project.clips[0].muted);

        // Both camelCase and snake_case aliases deserialize cleanly
        let mute_camel: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "set_clip_mute",
            "clipId": clip_id,
            "muted": true
        }))
        .unwrap();
        apply_edit_to_project(&mut project, mute_camel).unwrap();
        assert!(project.clips[0].muted);
        assert!((project.clips[0].volume - 0.65).abs() < 1e-6);

        let unmute_snake: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "set_clip_mute",
            "clip_id": clip_id,
            "muted": false
        }))
        .unwrap();
        apply_edit_to_project(&mut project, unmute_snake).unwrap();
        assert!(!project.clips[0].muted);

        // Build multitrack filter graph mixing muted voiced clip + active voiced clip (with transition) + muted silent clip + BGM
        let mut c1 = make_clip("muted_voiced.mp4", 4000);
        c1.speed = 2.0; // eff_dur = 2.0s
        c1.muted = true;

        let mut c2 = make_clip("active_voiced.mp4", 3000);
        c2.volume = 0.9;
        c2.muted = false;
        c2.transition_in = Some(VideoTransition {
            kind: VideoTransitionKind::Dissolve,
            duration_ms: 500,
        });

        let mut c3 = make_clip("muted_silent.mp4", 2000);
        c3.muted = true;

        let sources = vec![
            (
                c1,
                PathBuf::from("c1.mp4"),
                MediaProbe {
                    duration_ms: 4000,
                    width: 1280,
                    height: 720,
                    has_audio: true,
                },
            ),
            (
                c2,
                PathBuf::from("c2.mp4"),
                MediaProbe {
                    duration_ms: 3000,
                    width: 1280,
                    height: 720,
                    has_audio: true,
                },
            ),
            (
                c3,
                PathBuf::from("c3.mp4"),
                MediaProbe {
                    duration_ms: 2000,
                    width: 1280,
                    height: 720,
                    has_audio: false,
                },
            ),
        ];
        let audio_sources = vec![(
            VideoAudioClip {
                id: "bgm-1".into(),
                media_id: Uuid::new_v4().to_string(),
                name: "bgm.mp3".into(),
                source_duration_ms: 15_000,
                start_ms: 0,
                in_ms: 0,
                out_ms: 6000,
                volume: 0.5,
                fade_in_ms: 0,
                fade_out_ms: 0,
            },
            PathBuf::from("bgm.mp3"),
        )];

        let graph =
            build_multitrack_filter_graph(&sources, &[], &audio_sources, 1280, 720, 30, None);

        // Clip 0 is muted: source audio [0:a:0] is skipped and replaced by duration-aligned anullsrc
        assert!(
            !graph.contains("[0:a:0]"),
            "静音片段不应引用原始音轨 [0:a:0]：{graph}"
        );
        assert!(
            graph.contains(
                "anullsrc=channel_layout=stereo:sample_rate=48000:d=2.000,aformat=sample_fmts=fltp:channel_layouts=stereo[a0]"
            ),
            "静音片段应输出对齐有效时长的静音流 [a0]：{graph}"
        );
        // Clip 1 is unmuted: keeps source audio [1:a:0] and aligns acrossfade with [a0]
        assert!(graph.contains("[1:a:0]atrim=start=0.000:end=3.000"));
        assert!(graph.contains("[a0][a1]acrossfade=d=0.500:c1=tri:c2=tri[ax1]"));
        // Clip 2 has no audio + muted: produces clean silent stream [a2] and concats with [ax1]
        assert!(!graph.contains("[2:a:0]"));
        assert!(graph.contains("d=2.000,aformat=sample_fmts=fltp:channel_layouts=stereo[a2]"));
        assert!(graph.contains("[ax1][a2]concat=n=2:v=0:a=1[abase]"));
        // BGM still mixes with [abase]
        assert!(graph.contains("[abase][bgm0]amix=inputs=2:duration=first"));
    }

    #[test]
    fn move_overlay_validates_timing_and_updates_range() {
        let mut project = synthetic_project();
        let ov_id = Uuid::new_v4().to_string();
        apply_edit_to_project(
            &mut project,
            VideoEdit::AddOverlay {
                overlay: VideoTextOverlay {
                    id: ov_id.clone(),
                    text: "字幕位置测试".into(),
                    start_ms: 500,
                    end_ms: 2500,
                    x_ratio: 0.5,
                    y_ratio: 0.84,
                    font_size: 48,
                    color: "#F4F2FF".into(),
                    bg_color: None,
                    style: "title".into(),
                },
            },
        )
        .unwrap();

        let move_camel: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "move_overlay",
            "overlayId": ov_id,
            "startMs": 1200,
            "endMs": 4200
        }))
        .unwrap();
        apply_edit_to_project(&mut project, move_camel).unwrap();
        assert_eq!(project.overlays[0].start_ms, 1200);
        assert_eq!(project.overlays[0].end_ms, 4200);
        assert_eq!(project.overlays[0].text, "字幕位置测试");
        assert_eq!(project.overlays[0].style, "title");

        let move_snake: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "move_overlay",
            "overlay_id": ov_id,
            "start_ms": 2000,
            "end_ms": 5500
        }))
        .unwrap();
        apply_edit_to_project(&mut project, move_snake).unwrap();
        assert_eq!(project.overlays[0].start_ms, 2000);
        assert_eq!(project.overlays[0].end_ms, 5500);

        // Reject invalid ranges and missing overlay ids
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::MoveOverlay {
                    overlay_id: ov_id.clone(),
                    start_ms: 3000,
                    end_ms: 3000,
                }
            )
            .is_err()
        );
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::MoveOverlay {
                    overlay_id: ov_id.clone(),
                    start_ms: 4000,
                    end_ms: 2000,
                }
            )
            .is_err()
        );
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::MoveOverlay {
                    overlay_id: ov_id,
                    start_ms: 0,
                    end_ms: MAX_DURATION_MS + 1,
                }
            )
            .is_err()
        );
        assert!(matches!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::MoveOverlay {
                    overlay_id: "missing-overlay".into(),
                    start_ms: 0,
                    end_ms: 1000,
                }
            ),
            Err(VideoServiceError::ProjectNotFound)
        ));
    }

    #[test]
    fn update_audio_updates_fields_inherits_empty_media_and_validates_bounds() {
        let mut project = synthetic_project();
        let audio_id = Uuid::new_v4().to_string();
        let media_id = Uuid::new_v4().to_string();
        apply_edit_to_project(
            &mut project,
            VideoEdit::AddAudio {
                audio: VideoAudioClip {
                    id: audio_id.clone(),
                    media_id: media_id.clone(),
                    name: "theme.mp3".into(),
                    source_duration_ms: 30_000,
                    start_ms: 0,
                    in_ms: 0,
                    out_ms: 12_000,
                    volume: 0.8,
                    fade_in_ms: 200,
                    fade_out_ms: 300,
                },
            },
        )
        .unwrap();

        // Update with empty mediaId/name and sourceDurationMs=0: inherits original immutable source metadata
        let edit: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "update_audio",
            "audio": {
                "id": audio_id,
                "mediaId": "",
                "name": "",
                "sourceDurationMs": 0,
                "startMs": 1500,
                "inMs": 1000,
                "outMs": 9000,
                "volume": 0.45,
                "fadeInMs": 600,
                "fadeOutMs": 900
            }
        }))
        .unwrap();
        apply_edit_to_project(&mut project, edit).unwrap();

        let updated = &project.audio_clips[0];
        assert_eq!(updated.id, audio_id);
        assert_eq!(updated.media_id, media_id);
        assert_eq!(updated.name, "theme.mp3");
        assert_eq!(updated.source_duration_ms, 30_000);
        assert_eq!(updated.start_ms, 1500);
        assert_eq!(updated.in_ms, 1000);
        assert_eq!(updated.out_ms, 9000);
        assert!((updated.volume - 0.45).abs() < 1e-6);
        assert_eq!(updated.fade_in_ms, 600);
        assert_eq!(updated.fade_out_ms, 900);

        // Reject out-of-range volume / timing / missing id without mutating existing clip
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::UpdateAudio {
                    audio: VideoAudioClip {
                        id: audio_id.clone(),
                        media_id: String::new(),
                        name: "theme.mp3".into(),
                        source_duration_ms: 0,
                        start_ms: 1500,
                        in_ms: 1000,
                        out_ms: 9000,
                        volume: 3.5,
                        fade_in_ms: 200,
                        fade_out_ms: 200,
                    },
                }
            )
            .is_err()
        );
        assert!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::UpdateAudio {
                    audio: VideoAudioClip {
                        id: audio_id.clone(),
                        media_id: String::new(),
                        name: "theme.mp3".into(),
                        source_duration_ms: 0,
                        start_ms: 1500,
                        in_ms: 9000,
                        out_ms: 5000,
                        volume: 0.5,
                        fade_in_ms: 0,
                        fade_out_ms: 0,
                    },
                }
            )
            .is_err()
        );
        assert!(matches!(
            apply_edit_to_project(
                &mut project,
                VideoEdit::UpdateAudio {
                    audio: VideoAudioClip {
                        id: "missing-audio".into(),
                        media_id: media_id.clone(),
                        name: "missing.mp3".into(),
                        source_duration_ms: 10_000,
                        start_ms: 0,
                        in_ms: 0,
                        out_ms: 5000,
                        volume: 1.0,
                        fade_in_ms: 0,
                        fade_out_ms: 0,
                    },
                }
            ),
            Err(VideoServiceError::ProjectNotFound)
        ));
        assert!((project.audio_clips[0].volume - 0.45).abs() < 1e-6);
    }

    #[test]
    fn video_project_and_clip_legacy_json_default_history_and_mute_flags() {
        let project_id = Uuid::new_v4().to_string();
        let clip_id = Uuid::new_v4().to_string();
        let media_id = Uuid::new_v4().to_string();
        let legacy_project: VideoProject = serde_json::from_value(serde_json::json!({
            "id": project_id,
            "name": "Legacy",
            "zoom": 60.0,
            "clips": [{
                "id": clip_id,
                "mediaId": media_id,
                "name": "legacy.mp4",
                "sourceDurationMs": 5000,
                "inMs": 0,
                "outMs": 5000
            }],
            "updatedAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(!legacy_project.can_undo);
        assert!(!legacy_project.can_redo);
        assert_eq!(legacy_project.undo_count, 0);
        assert_eq!(legacy_project.redo_count, 0);
        assert!(!legacy_project.clips[0].muted);

        let serialized = serde_json::to_value(&legacy_project).unwrap();
        assert_eq!(serialized["canUndo"], false);
        assert_eq!(serialized["canRedo"], false);
        assert_eq!(serialized["undoCount"], 0);
        assert_eq!(serialized["redoCount"], 0);
        assert_eq!(serialized["clips"][0]["muted"], false);
        assert_eq!(serialized["pipClips"], serde_json::json!([]));
    }

    #[test]
    fn pip_add_update_remove_and_40_step_undo_redo() {
        let (service, dir) = test_service();
        let project = service.create_project("PiP Keyframes").unwrap();
        assert!(project.pip_clips.is_empty());

        let media_id = Uuid::new_v4().to_string();
        let pip_id = Uuid::new_v4().to_string();

        // AddPip via JSON camelCase with unsorted keyframes -> normalized by time_ms
        let add_edit: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "add_pip",
            "pip": {
                "id": pip_id,
                "name": "logo.png",
                "mediaId": media_id,
                "startMs": 500,
                "durationMs": 4000,
                "xNorm": 0.25,
                "yNorm": 0.3,
                "scale": 0.4,
                "opacity": 0.9,
                "keyframes": [
                    { "timeMs": 2000, "xNorm": 0.75, "yNorm": 0.6, "scale": 0.5, "opacity": 0.8 },
                    { "timeMs": 0, "xNorm": 0.2, "yNorm": 0.2, "scale": 0.3, "opacity": 1.0 }
                ]
            }
        }))
        .unwrap();
        let p1 = service.edit_project(&project.id, add_edit).unwrap();
        assert_eq!(p1.pip_clips.len(), 1);
        assert_eq!(p1.pip_clips[0].keyframes.len(), 2);
        assert_eq!(p1.pip_clips[0].keyframes[0].time_ms, 0);
        assert_eq!(p1.pip_clips[0].keyframes[1].time_ms, 2000);
        assert_eq!(p1.undo_count, 1);

        // UpdatePip with empty mediaId inherits original media_id and updates keyframes
        let update_edit: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "update_pip",
            "pip": {
                "id": pip_id,
                "name": "logo-moved.png",
                "mediaId": "",
                "startMs": 1000,
                "durationMs": 3500,
                "xNorm": 0.6,
                "yNorm": 0.5,
                "scale": 0.55,
                "opacity": 0.75,
                "keyframes": [
                    { "timeMs": 0, "xNorm": 0.1, "yNorm": 0.1, "scale": 0.3, "opacity": 0.5 },
                    { "timeMs": 1500, "xNorm": 0.85, "yNorm": 0.75, "scale": 0.6, "opacity": 1.0 }
                ]
            }
        }))
        .unwrap();
        let p2 = service.edit_project(&project.id, update_edit).unwrap();
        assert_eq!(p2.pip_clips[0].media_id, media_id);
        assert_eq!(p2.pip_clips[0].name, "logo-moved.png");
        assert_eq!(p2.pip_clips[0].start_ms, 1000);
        assert!((p2.pip_clips[0].scale - 0.55).abs() < 1e-6);

        // Push 40 more PiP updates to exercise the 40-step Undo/Redo cap on pip_clips
        for step in 1..=40_u32 {
            service
                .edit_project(
                    &project.id,
                    VideoEdit::UpdatePip {
                        pip: VideoPipClip {
                            id: pip_id.clone(),
                            name: format!("step-{step}"),
                            media_id: String::new(),
                            start_ms: 1000 + u64::from(step) * 10,
                            duration_ms: 3500,
                            x_norm: 0.5,
                            y_norm: 0.5,
                            scale: 0.35 + (step as f32) * 0.01,
                            opacity: 1.0,
                            keyframes: Vec::new(),
                        },
                    },
                )
                .unwrap();
        }
        let latest = service.get_project(&project.id).unwrap();
        assert_eq!(latest.undo_count, MAX_UNDO_STEPS);
        assert_eq!(latest.pip_clips[0].name, "step-40");

        // Undo 2 steps -> step-38, then Redo 1 step -> step-39
        let u1 = service.undo_project(&project.id).unwrap();
        assert_eq!(u1.pip_clips[0].name, "step-39");
        let u2 = service.undo_project(&project.id).unwrap();
        assert_eq!(u2.pip_clips[0].name, "step-38");
        let r1 = service.redo_project(&project.id).unwrap();
        assert_eq!(r1.pip_clips[0].name, "step-39");

        // RemovePip supports snake_case alias pip_id and is undoable
        let remove_edit: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "remove_pip",
            "pip_id": pip_id
        }))
        .unwrap();
        let removed = service.edit_project(&project.id, remove_edit).unwrap();
        assert!(removed.pip_clips.is_empty());

        let restored = service.undo_project(&project.id).unwrap();
        assert_eq!(restored.pip_clips.len(), 1);
        assert_eq!(restored.pip_clips[0].id, pip_id);

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn attach_gallery_pip_registers_transparent_png_and_supports_undo() {
        let (service, dir) = test_service();
        let project = service.create_project("Sticker Demo").unwrap();

        // Generate a real RGBA PNG with semi-transparent pixels
        let img = RgbaImage::from_pixel(128, 64, Rgba([120, 90, 255, 160]));
        let mut png_bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .unwrap();
        let png_bytes = png_bytes.into_inner();

        let attached = service
            .attach_gallery_pip(
                &project.id,
                "透明徽章",
                &png_bytes,
                "image/png",
                1200,
                3500,
            )
            .unwrap();
        assert_eq!(attached.pip_clips.len(), 1);
        let pip = &attached.pip_clips[0];
        assert_eq!(pip.name, "透明徽章");
        assert_eq!(pip.start_ms, 1200);
        assert_eq!(pip.duration_ms, 3500);
        assert!((pip.scale - 0.35).abs() < 1e-6);
        assert!((pip.opacity - 1.0).abs() < 1e-6);
        assert!(attached.can_undo);
        assert_eq!(attached.undo_count, 1);

        // Registered asset preserves exact PNG bytes on disk
        let record = service.media_record(&pip.media_id).unwrap();
        let stored_path = service.asset_path(&record).unwrap();
        assert_eq!(fs::read(stored_path).unwrap(), png_bytes);

        // Undo removes the attached PiP clip, Redo brings it back
        let undone = service.undo_project(&project.id).unwrap();
        assert!(undone.pip_clips.is_empty());
        let redone = service.redo_project(&project.id).unwrap();
        assert_eq!(redone.pip_clips.len(), 1);
        assert_eq!(redone.pip_clips[0].media_id, pip.media_id);

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn multitrack_filter_graph_with_pip_keyframes_and_zero_pip_equivalence() {
        let c1 = make_clip("main.mp4", 6000);
        let sources = vec![(
            c1,
            PathBuf::from("main.mp4"),
            MediaProbe {
                duration_ms: 6000,
                width: 1280,
                height: 720,
                has_audio: true,
            },
        )];
        let overlays = vec![OverlayRenderSpec {
            overlay: VideoTextOverlay {
                id: "sub-1".into(),
                text: "字幕在画中画之上".into(),
                start_ms: 500,
                end_ms: 4500,
                x_ratio: 0.5,
                y_ratio: 0.84,
                font_size: 44,
                color: "#F4F2FF".into(),
                bg_color: None,
                style: "subtitle".into(),
            },
            text_file: PathBuf::from(r"D:\exports\sub_0.txt"),
        }];
        let audio_sources = vec![(
            VideoAudioClip {
                id: "bgm-1".into(),
                media_id: Uuid::new_v4().to_string(),
                name: "bgm.mp3".into(),
                source_duration_ms: 10_000,
                start_ms: 0,
                in_ms: 0,
                out_ms: 6000,
                volume: 0.6,
                fade_in_ms: 0,
                fade_out_ms: 0,
            },
            PathBuf::from("bgm.mp3"),
        )];

        // 1. Zero-PiP filter graph must be 100% byte-identical to legacy build_multitrack_filter_graph
        let legacy = build_multitrack_filter_graph(
            &sources,
            &overlays,
            &audio_sources,
            1280,
            720,
            30,
            None,
        );
        let zero_pip = build_multitrack_filter_graph_with_pips(
            &sources,
            &[],
            &overlays,
            &audio_sources,
            1280,
            720,
            30,
            None,
        );
        assert_eq!(legacy, zero_pip);

        // 2. Animated keyframe PiP + static PiP composited strictly between [vbase] and T1 subtitles
        let pip_sources = vec![
            (
                VideoPipClip {
                    id: "pip-anim".into(),
                    name: "sticker.png".into(),
                    media_id: Uuid::new_v4().to_string(),
                    start_ms: 1000,
                    duration_ms: 3000,
                    x_norm: 0.2,
                    y_norm: 0.2,
                    scale: 0.35,
                    opacity: 0.85,
                    keyframes: vec![
                        PipKeyframe {
                            time_ms: 0,
                            x_norm: 0.2,
                            y_norm: 0.3,
                            scale: 0.25,
                            opacity: 0.85,
                        },
                        PipKeyframe {
                            time_ms: 2000,
                            x_norm: 0.8,
                            y_norm: 0.7,
                            scale: 0.45,
                            opacity: 0.85,
                        },
                    ],
                },
                PathBuf::from("sticker.png"),
            ),
            (
                VideoPipClip {
                    id: "pip-static".into(),
                    name: "watermark.png".into(),
                    media_id: Uuid::new_v4().to_string(),
                    start_ms: 0,
                    duration_ms: 5000,
                    x_norm: 0.9,
                    y_norm: 0.1,
                    scale: 0.2,
                    opacity: 0.7,
                    keyframes: Vec::new(),
                },
                PathBuf::from("watermark.png"),
            ),
        ];

        let graph = build_multitrack_filter_graph_with_pips(
            &sources,
            &pip_sources,
            &overlays,
            &audio_sources,
            1280,
            720,
            30,
            None,
        );

        // Input indices: 0 = main clip, 1 = bgm audio, 2 = pip0, 3 = pip1
        assert!(
            graph.contains("[2:v:0]scale=w='max(2,trunc(1280*("),
            "dynamic scale keyframe expression missing: {graph}"
        );
        assert!(
            graph.contains("format=rgba,colorchannelmixer=aa=0.850[pip0]"),
            "pip0 alpha channel mixer missing: {graph}"
        );
        assert!(
            graph.contains("[vbase][pip0]overlay=x='W*(if(lt(t,1.000),0.2000,if(lt(t,3.000),(0.2000+(0.6000)*(t-1.000)/2.000),0.8000)))-w/2'"),
            "pip0 piecewise linear x interpolation missing: {graph}"
        );
        assert!(
            graph.contains(":eof_action=pass:enable='between(t,1.000,4.000)'[vp0]"),
            "pip0 enable range missing: {graph}"
        );
        // Static pip1: 1280 * 0.2 = 256px
        assert!(
            graph.contains("[3:v:0]scale=256:-2:flags=lanczos,format=rgba,colorchannelmixer=aa=0.700[pip1]"),
            "pip1 static scale/alpha missing: {graph}"
        );
        assert!(
            graph.contains("[vp0][pip1]overlay=x='W*0.9000-w/2':y='H*0.1000-h/2':eof_action=pass:enable='between(t,0.000,5.000)'[vpips]"),
            "pip1 composite into [vpips] missing: {graph}"
        );
        // T1 subtitles draw on top of [vpips] and produce [vout]
        assert!(
            graph.contains("[vpips]drawtext="),
            "subtitles must composite after PiP track: {graph}"
        );
        assert!(graph.contains("[vout]"));
    }

    #[test]
    fn srt_parse_and_export_round_trip_with_multiline_and_bom() {
        let srt = "\u{feff}1\r\n00:00:00,500 --> 00:00:02,250\r\n月影入画室\r\n第二行测试\r\n\r\n2\r\n00:01:05.75 --> 00:01:09,000 align:center\r\n星河落纸端\r\n";
        let overlays = parse_srt_to_overlays(srt);
        assert_eq!(overlays.len(), 2);

        assert_eq!(overlays[0].start_ms, 500);
        assert_eq!(overlays[0].end_ms, 2250);
        assert_eq!(overlays[0].text, "月影入画室\n第二行测试");
        assert_eq!(overlays[0].style, "subtitle");

        assert_eq!(overlays[1].start_ms, 65_750);
        assert_eq!(overlays[1].end_ms, 69_000);
        assert_eq!(overlays[1].text, "星河落纸端");

        // Export back to canonical SRT and re-parse for lossless round-trip
        let exported = export_overlays_to_srt(&overlays);
        assert!(exported.contains("1\n00:00:00,500 --> 00:00:02,250\n月影入画室\n第二行测试"));
        assert!(exported.contains("2\n00:01:05,750 --> 00:01:09,000\n星河落纸端"));

        let reparsed = VideoService::parse_srt_to_overlays(&exported);
        assert_eq!(reparsed.len(), 2);
        assert_eq!(reparsed[0].start_ms, 500);
        assert_eq!(reparsed[0].end_ms, 2250);
        assert_eq!(reparsed[0].text, "月影入画室\n第二行测试");
        assert_eq!(reparsed[1].start_ms, 65_750);
        assert_eq!(reparsed[1].end_ms, 69_000);
        assert_eq!(reparsed[1].text, "星河落纸端");
        assert_eq!(VideoService::export_overlays_to_srt(&reparsed), exported);
    }

    #[test]
    fn import_srt_edit_supports_append_replace_and_undo() {
        let (service, dir) = test_service();
        let project = service.create_project("SRT Import").unwrap();

        let srt_a = "1\n00:00:00,000 --> 00:00:01,500\n第一幕开场\n";
        let srt_b = "1\n00:00:02,000 --> 00:00:04,000\n第二幕推进\n\n2\n00:00:04,500 --> 00:00:06,000\n第三幕收尾\n";

        let p1 = service
            .edit_project(
                &project.id,
                VideoEdit::ImportSrt {
                    srt: srt_a.into(),
                    replace: false,
                },
            )
            .unwrap();
        assert_eq!(p1.overlays.len(), 1);
        assert_eq!(p1.overlays[0].text, "第一幕开场");

        // Append mode keeps existing overlays and adds new ones
        let append_edit: VideoEdit = serde_json::from_value(serde_json::json!({
            "operation": "import_srt",
            "srt": srt_b
        }))
        .unwrap();
        let p2 = service.edit_project(&project.id, append_edit).unwrap();
        assert_eq!(p2.overlays.len(), 3);

        // Replace mode swaps out all existing overlays
        let p3 = service
            .edit_project(
                &project.id,
                VideoEdit::ImportSrt {
                    srt: srt_a.into(),
                    replace: true,
                },
            )
            .unwrap();
        assert_eq!(p3.overlays.len(), 1);
        assert_eq!(p3.overlays[0].text, "第一幕开场");

        // Undo restores the 3-subtitle state
        let undone = service.undo_project(&project.id).unwrap();
        assert_eq!(undone.overlays.len(), 3);

        // Invalid/empty SRT is rejected cleanly
        assert!(
            service
                .edit_project(
                    &project.id,
                    VideoEdit::ImportSrt {
                        srt: "not valid srt".into(),
                        replace: false,
                    }
                )
                .is_err()
        );

        drop(service);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "requires local ffmpeg and ffprobe with H.264, VP9, AAC and Opus encoders"]
    fn synthetic_video_exports_in_both_formats() {
        let dir = std::env::temp_dir().join(format!("studio-video-smoke-{}", Uuid::new_v4()));
        let service = VideoService::open_at(&dir, VideoConfig::default()).unwrap();
        let input = dir.join("synthetic.mp4");
        let mut args: Vec<OsString> = [
            "-hide_banner",
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=blue:s=160x120:r=30:d=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(input.as_os_str().to_owned());
        run_tool(&service.ffmpeg_path(), &args, 30_000).unwrap();
        let media = service
            .import_media("synthetic.mp4", fs::File::open(input).unwrap())
            .unwrap();
        let project = service.create_project("Synthetic export").unwrap();
        let project = service.add_clip(&project.id, &media.media_id).unwrap();
        assert_eq!(project.clips.len(), 1);
        for (format, expected_mime) in [("mp4", "video/mp4"), ("webm", "video/webm")] {
            let (job, created) = service
                .enqueue_export(Uuid::new_v4(), &project.id, format)
                .unwrap();
            assert!(created);
            let receipt = service.run_export_job(job.job_id).unwrap();
            assert_eq!(
                receipt.state,
                JobState::Succeeded,
                "{format}: {:?}",
                receipt.error
            );
            let artifact = &receipt.artifacts[0];
            let id = Uuid::parse_str(&artifact.asset_id).unwrap();
            let (path, mime) = service.video_asset_path(id).unwrap().unwrap();
            assert_eq!(mime, expected_mime);
            assert_eq!(fs::metadata(&path).unwrap().len(), artifact.bytes);
            let probe = service.probe_media(&path).unwrap();
            assert_eq!((probe.width, probe.height), (160, 120));
            assert!((950..=1100).contains(&probe.duration_ms));
        }
        drop(service);
        let _ = fs::remove_dir_all(dir);
    }
}
