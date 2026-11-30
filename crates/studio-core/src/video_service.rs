use super::gallery_service::{
    GalleryThumbnail, MAX_THUMBNAIL_BYTES, read_thumbnail_cache, write_thumbnail_cache,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use studio_api::{ApiError, ApiErrorCode, ArtifactRef, GalleryItem, JobReceipt, JobState};
use thiserror::Error;
use uuid::Uuid;

const MAX_CLIPS: usize = 256;
const MAX_DURATION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const MAX_DIMENSION: u32 = 3840;
const OUTPUT_CAPTURE_LIMIT: usize = 1024 * 1024;
const MAX_VIDEO_THUMBNAIL_INPUT_BYTES: u64 = 512 * 1024 * 1024;
const VIDEO_THUMBNAIL_TIMEOUT_MS: u64 = 8000;
const VIDEO_THUMBNAIL_EDGE: u32 = 320;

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
    #[error("FFmpeg/ffprobe exited with code {0}")]
    ToolFailed(i32),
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoProject {
    pub id: String,
    pub name: String,
    pub zoom: f32,
    pub clips: Vec<VideoClip>,
    pub updated_at: String,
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
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoMediaRef {
    pub media_id: String,
    pub file_name: String,
    pub media_type: String,
    pub bytes: u64,
    pub duration_ms: Option<u64>,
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

#[derive(Debug)]
struct ProgramOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
}

pub struct VideoService {
    data_dir: PathBuf,
    media_dir: PathBuf,
    export_dir: PathBuf,
    db: Mutex<Connection>,
    thumbnail_lock: Mutex<()>,
    config: VideoConfig,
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
            "CREATE TABLE IF NOT EXISTS projects (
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
             );",
        )?;
        Ok(Self {
            data_dir,
            media_dir,
            export_dir,
            db: Mutex::new(db),
            thumbnail_lock: Mutex::new(()),
            config,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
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
        raw.into_iter()
            .map(|(id, name, json, updated)| decode_project(&id, &name, &json, &updated))
            .collect()
    }

    pub fn get_project(&self, project_id: &str) -> Result<VideoProject, VideoServiceError> {
        let db = self.db()?;
        load_project(&db, project_id)
    }

    pub fn create_project(&self, name: &str) -> Result<VideoProject, VideoServiceError> {
        let name = validate_project_name(name)?;
        let id = Uuid::new_v4().to_string();
        let updated_at = Utc::now().to_rfc3339();
        let document = ProjectDocument {
            version: 1,
            zoom: 60.0,
            clips: Vec::new(),
        };
        let encoded = serde_json::to_string(&document)?;
        let db = self.db()?;
        db.execute(
            "INSERT INTO projects(id,title,project_json,updated_at) VALUES(?1,?2,?3,?4)",
            params![id, name, encoded, updated_at],
        )?;
        Ok(VideoProject {
            id,
            name: name.to_owned(),
            zoom: 60.0,
            clips: Vec::new(),
            updated_at,
        })
    }

    /// Copies an uploaded, user-selected video stream into app-owned storage.
    /// The caller must not pass a source path from an HTTP body; upload bytes instead.
    pub fn import_media<R: Read>(
        &self,
        filename: &str,
        reader: R,
    ) -> Result<VideoMediaRef, VideoServiceError> {
        let (file_name, extension, media_type) = validate_video_filename(filename)?;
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
                "video upload is empty".into()
            } else {
                "video upload exceeds the configured byte limit".into()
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
        let insert = self.db()?.execute(
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,?3,?4,?5,?6,NULL,'media',?7)",
            params![id, stored_name, file_name, extension, media_type, byte_len as i64, Utc::now().to_rfc3339()],
        );
        if let Err(error) = insert {
            let _ = fs::remove_file(&final_path);
            return Err(error.into());
        }
        Ok(VideoMediaRef {
            media_id: id,
            file_name,
            media_type,
            bytes: byte_len,
            duration_ms: None,
        })
    }

    /// Probes the uploaded media with ffprobe and appends it to a project in timeline order.
    pub fn add_clip(
        &self,
        project_id: &str,
        media_id: &str,
    ) -> Result<VideoProject, VideoServiceError> {
        let media = self.media_record(media_id)?;
        let path = self.asset_path(&media)?;
        let probe = self.probe_media(&path)?;
        {
            let db = self.db()?;
            db.execute(
                "UPDATE video_assets SET duration_ms=?2 WHERE id=?1",
                params![media.id, probe.duration_ms as i64],
            )?;
        }
        let mut project = self.get_project(project_id)?;
        if project.clips.len() >= MAX_CLIPS {
            return Err(VideoServiceError::InvalidRequest(
                "project clip limit reached".into(),
            ));
        }
        project.clips.push(VideoClip {
            id: Uuid::new_v4().to_string(),
            media_id: media.id,
            name: media.file_name,
            source_duration_ms: probe.duration_ms,
            in_ms: 0,
            out_ms: probe.duration_ms,
        });
        self.save_project(&mut project)?;
        Ok(project)
    }

    pub fn edit_project(
        &self,
        project_id: &str,
        edit: VideoEdit,
    ) -> Result<VideoProject, VideoServiceError> {
        let mut project = self.get_project(project_id)?;
        apply_edit_to_project(&mut project, edit)?;
        self.save_project(&mut project)?;
        Ok(project)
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
            "INSERT INTO video_export_jobs(id,request_id,project_id,format,state,receipt_json,created_at,updated_at) VALUES(?1,?2,?3,?4,'queued',?5,?6,?6)",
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
        let result = self.render_project(&project_id, VideoExportFormat::parse(&format)?);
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
            "1",
            "-filter_threads",
            "1",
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
            OsString::from("-threads"),
            OsString::from("1"),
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
        if record.stored_name != expected_name || !is_video_extension(&record.extension) {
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
    ) -> Result<ArtifactRef, VideoServiceError> {
        let project = self.get_project(project_id)?;
        if project.clips.is_empty() {
            return Err(VideoServiceError::InvalidRequest(
                "project has no clips to export".into(),
            ));
        }
        let mut sources = Vec::with_capacity(project.clips.len());
        for clip in &project.clips {
            validate_clip(clip)?;
            let media = self.media_record(&clip.media_id)?;
            let path = self.asset_path(&media)?;
            let probe = self.probe_media(&path)?;
            if clip.out_ms > probe.duration_ms.saturating_add(1000) {
                return Err(VideoServiceError::InvalidRequest(
                    "clip trim exceeds source duration".into(),
                ));
            }
            sources.push((clip.clone(), path, probe));
        }
        let (width, height) = output_dimensions(sources[0].2.width, sources[0].2.height)?;
        let filter = build_filter_graph(&sources, width, height);
        let asset_id = Uuid::new_v4();
        let temporary = self
            .export_dir
            .join(format!("{asset_id}.part.{}", format.extension()));
        let final_name = format!("{asset_id}.{}", format.extension());
        let final_path = self.export_dir.join(&final_name);
        let mut args = vec![
            OsString::from("-hide_banner"),
            OsString::from("-nostdin"),
            OsString::from("-y"),
            OsString::from("-v"),
            OsString::from("error"),
        ];
        for (_, path, _) in &sources {
            args.push(OsString::from("-protocol_whitelist"));
            args.push(OsString::from("file,crypto,data"));
            args.push(OsString::from("-i"));
            args.push(path.as_os_str().to_owned());
        }
        args.extend([
            OsString::from("-filter_complex"),
            OsString::from(filter),
            OsString::from("-map"),
            OsString::from("[vout]"),
            OsString::from("-map"),
            OsString::from("[aout]"),
            OsString::from("-r"),
            OsString::from("30"),
        ]);
        match format {
            VideoExportFormat::Mp4 => args.extend([
                OsString::from("-c:v"),
                OsString::from("libx264"),
                OsString::from("-preset"),
                OsString::from("medium"),
                OsString::from("-crf"),
                OsString::from("20"),
                OsString::from("-pix_fmt"),
                OsString::from("yuv420p"),
                OsString::from("-c:a"),
                OsString::from("aac"),
                OsString::from("-b:a"),
                OsString::from("192k"),
                OsString::from("-movflags"),
                OsString::from("+faststart"),
                OsString::from("-f"),
                OsString::from("mp4"),
            ]),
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
        let output = run_tool(&self.ffmpeg_path(), &args, self.config.command_timeout_ms);
        if let Err(error) = output {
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
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,?3,?4,?5,?6,NULL,'export',?7)",
            params![asset_id.to_string(), final_name, format!("export.{}", format.extension()), format.extension(), format.media_type(), metadata.len() as i64, now],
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
            "UPDATE video_export_jobs SET state='running',receipt_json=?2,updated_at=?3 WHERE id=?1 AND state='queued'",
            params![job_id.to_string(), serde_json::to_string(&receipt)?, receipt.updated_at],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some((row.0, row.1, receipt)))
    }

    fn save_export_receipt(
        &self,
        job_id: Uuid,
        receipt: &JobReceipt,
    ) -> Result<(), VideoServiceError> {
        let db = self.db()?;
        db.execute(
            "UPDATE video_export_jobs SET state=?2,receipt_json=?3,updated_at=?4 WHERE id=?1",
            params![
                job_id.to_string(),
                serde_json::to_string(&receipt.state)?,
                serde_json::to_string(receipt)?,
                receipt.updated_at
            ],
        )?;
        Ok(())
    }
}

fn validate_project_name(name: &str) -> Result<&str, VideoServiceError> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) || name.len() > 200 {
        return Err(VideoServiceError::InvalidRequest(
            "project name must be 1 to 200 non-control characters".into(),
        ));
    }
    Ok(name)
}

fn validate_video_filename(filename: &str) -> Result<(String, String, String), VideoServiceError> {
    let base = filename
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or_default()
        .trim();
    if base.is_empty() || base.len() > 240 || base.chars().any(char::is_control) {
        return Err(VideoServiceError::InvalidRequest(
            "video filename is invalid".into(),
        ));
    }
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
    Ok((base.to_owned(), extension, media_type.to_owned()))
}

fn is_video_extension(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v"
    )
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
    let mut project = VideoProject {
        id: id.to_owned(),
        name: name.to_owned(),
        zoom: document.zoom,
        clips: document.clips,
        updated_at: updated_at.to_owned(),
    };
    validate_project_clips(&project)?;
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
    validate_project_clips(project)?;
    project.updated_at = Utc::now().to_rfc3339();
    let document = ProjectDocument {
        version: 1,
        zoom: project.zoom,
        clips: project.clips.clone(),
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

fn validate_project_clips(project: &VideoProject) -> Result<(), VideoServiceError> {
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
    let mut ids = std::collections::HashSet::new();
    for clip in &project.clips {
        validate_clip(clip)?;
        if !ids.insert(clip.id.as_str()) {
            return Err(VideoServiceError::InvalidRequest(
                "clip ids must be unique".into(),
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
        || clip.name.len() > 240
    {
        return Err(VideoServiceError::InvalidRequest(
            "clip name is invalid".into(),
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
    Ok(())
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
    }
    Ok(())
}

fn load_asset(db: &Connection, asset_id: &str) -> Result<Option<MediaRecord>, VideoServiceError> {
    db.query_row(
        "SELECT id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind FROM video_assets WHERE id=?1",
        [asset_id],
        |row| Ok(MediaRecord {
            id: row.get(0)?,
            stored_name: row.get(1)?,
            file_name: row.get(2)?,
            extension: row.get(3)?,
            media_type: row.get(4)?,
            byte_len: row.get::<_, i64>(5)?.max(0) as u64,
            duration_ms: row.get::<_, Option<i64>>(6)?.map(|value| value.max(0) as u64),
            kind: row.get(7)?,
        }),
    ).optional().map_err(VideoServiceError::from)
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
    let duration_ms = (duration * 1000.0).round() as u64;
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

fn build_filter_graph(
    sources: &[(VideoClip, PathBuf, MediaProbe)],
    width: u32,
    height: u32,
) -> String {
    let mut filters = Vec::new();
    let mut concat = Vec::new();
    for (index, (clip, _, probe)) in sources.iter().enumerate() {
        let start = clip.in_ms as f64 / 1000.0;
        let end = clip.out_ms as f64 / 1000.0;
        let duration = (clip.out_ms - clip.in_ms) as f64 / 1000.0;
        filters.push(format!("[{index}:v:0]trim=start={start:.3}:end={end:.3},setpts=PTS-STARTPTS,scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,fps=30,format=yuv420p[v{index}]"));
        if probe.has_audio {
            filters.push(format!("[{index}:a:0]atrim=start={start:.3}:end={end:.3},asetpts=PTS-STARTPTS,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[a{index}]"));
        } else {
            filters.push(format!(
                "anullsrc=channel_layout=stereo:sample_rate=48000:d={duration:.3}[a{index}]"
            ));
        }
        concat.push(format!("[v{index}][a{index}]"));
    }
    filters.push(format!(
        "{}concat=n={}:v=1:a=1[vout][aout]",
        concat.join(""),
        sources.len()
    ));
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

fn run_tool(
    program: &Path,
    args: &[OsString],
    timeout_ms: u64,
) -> Result<ProgramOutput, VideoServiceError> {
    let output = run_program(program, args, timeout_ms)?;
    if !output.status.success() {
        return Err(VideoServiceError::ToolFailed(
            output.status.code().unwrap_or(-1),
        ));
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
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
    let stdout_reader = thread::spawn(move || read_limited(stdout, OUTPUT_CAPTURE_LIMIT));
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
    let _stderr = stderr_reader.join().unwrap_or_default();
    Ok(ProgramOutput { status, stdout })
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
    let (code, retryable, message) = match error {
        VideoServiceError::ToolUnavailable => (
            ApiErrorCode::UnsupportedCapability,
            false,
            "FFmpeg or ffprobe is unavailable",
        ),
        VideoServiceError::ToolTimeout => {
            (ApiErrorCode::UpstreamError, true, "FFmpeg export timed out")
        }
        VideoServiceError::ToolFailed(_) | VideoServiceError::EmptyOutput => (
            ApiErrorCode::UpstreamError,
            true,
            "FFmpeg could not export this project; verify codecs and available disk space",
        ),
        VideoServiceError::InvalidMedia => (
            ApiErrorCode::InvalidRequest,
            false,
            "A project media file is missing or unreadable",
        ),
        _ => (ApiErrorCode::InternalError, false, "Video export failed"),
    };
    ApiError {
        code,
        message: message.into(),
        retryable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn synthetic_project() -> VideoProject {
        VideoProject {
            id: Uuid::new_v4().to_string(),
            name: "synthetic project".into(),
            zoom: 60.0,
            clips: vec![VideoClip {
                id: Uuid::new_v4().to_string(),
                media_id: Uuid::new_v4().to_string(),
                name: "fixture.mp4".into(),
                source_duration_ms: 10_000,
                in_ms: 0,
                out_ms: 10_000,
            }],
            updated_at: Utc::now().to_rfc3339(),
        }
    }

    fn test_service() -> (VideoService, PathBuf) {
        let dir = std::env::temp_dir().join(format!("studio-video-test-{}", Uuid::new_v4()));
        let service = VideoService::open_at(
            &dir,
            VideoConfig {
                ffmpeg_program: None,
                ffprobe_program: None,
                max_media_bytes: 1024,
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

    #[test]
    fn filters_are_built_from_validated_numeric_timing_not_shell_text() {
        let clip = VideoClip {
            id: Uuid::new_v4().to_string(),
            media_id: Uuid::new_v4().to_string(),
            name: "fixture.mp4".into(),
            source_duration_ms: 5000,
            in_ms: 1000,
            out_ms: 4000,
        };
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
}
