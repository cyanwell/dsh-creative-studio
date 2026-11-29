use chrono::DateTime;
use image::GenericImageView;
use rusqlite::OptionalExtension;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use studio_api::{GalleryItem, GalleryRecentResponse, JobReceipt, JobState};
use thiserror::Error;
use uuid::Uuid;

use super::StudioCore;
use super::video_service::{VideoService, VideoServiceError};

const MAX_IMAGE_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_IMAGE_ALLOC_BYTES: u64 = 96 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 24 * 1024 * 1024;
const THUMBNAIL_EDGE: u32 = 320;
pub(crate) const MAX_THUMBNAIL_BYTES: usize = 512 * 1024;

#[derive(Debug, Error)]
pub enum GalleryError {
    #[error("Gallery storage operation failed")]
    Storage(#[from] rusqlite::Error),
    #[error("Gallery receipt could not be decoded")]
    Receipt(#[from] serde_json::Error),
    #[error("Gallery file operation failed")]
    Io(#[from] io::Error),
    #[error("Gallery thumbnail lock is unavailable")]
    Lock,
    #[error("Gallery asset was not found")]
    NotFound,
    #[error("Image asset exceeds thumbnail limits")]
    ImageTooLarge,
    #[error("Image asset cannot be decoded")]
    InvalidImage,
    #[error("Video thumbnail operation failed")]
    Video(#[from] VideoServiceError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryThumbnail {
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

impl StudioCore {
    pub fn gallery_recent(
        &self,
        limit: usize,
        video: Option<&VideoService>,
    ) -> Result<GalleryRecentResponse, GalleryError> {
        let limit = limit.min(32);
        if limit == 0 {
            return Ok(GalleryRecentResponse { items: Vec::new() });
        }
        let rows = {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            let mut statement = db.prepare(
                "SELECT id,receipt_json FROM jobs WHERE state='succeeded' ORDER BY updated_at DESC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut items = Vec::new();
        for (stored_job_id, encoded) in rows {
            let (Ok(job_id), Some(encoded)) = (Uuid::parse_str(&stored_job_id), encoded) else {
                continue;
            };
            let Ok(receipt) = serde_json::from_str::<JobReceipt>(&encoded) else {
                continue;
            };
            if receipt.job_id != job_id || receipt.state != JobState::Succeeded {
                continue;
            }
            for artifact in receipt.artifacts {
                let Ok(asset_id) = Uuid::parse_str(&artifact.asset_id) else {
                    continue;
                };
                if image_extension(&artifact.media_type).is_none() {
                    continue;
                }
                let Some(path) =
                    image_asset_path(&self.data_dir, job_id, asset_id, &artifact.media_type)
                else {
                    continue;
                };
                if !file_is_readable(&path) {
                    continue;
                }
                items.push(GalleryItem {
                    job_id,
                    asset_id,
                    media_type: artifact.media_type,
                    created_at: receipt.updated_at.clone(),
                    width: artifact.width.unwrap_or(0),
                    height: artifact.height.unwrap_or(0),
                });
            }
        }

        if let Some(video) = video {
            items.extend(video.recent_export_gallery_items()?);
        }
        items.sort_by(|left, right| {
            completion_millis(&right.created_at)
                .cmp(&completion_millis(&left.created_at))
                .then_with(|| right.job_id.cmp(&left.job_id))
                .then_with(|| right.asset_id.cmp(&left.asset_id))
        });
        items.truncate(limit);
        Ok(GalleryRecentResponse { items })
    }

    pub fn image_thumbnail(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<GalleryThumbnail>, GalleryError> {
        let encoded = {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            db.query_row(
                "SELECT receipt_json FROM jobs WHERE id=?1 AND state='succeeded'",
                [job_id.to_string()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        };
        let Some(encoded) = encoded else {
            return Ok(None);
        };
        let receipt: JobReceipt = serde_json::from_str(&encoded)?;
        if receipt.job_id != job_id || receipt.state != JobState::Succeeded {
            return Ok(None);
        }
        let Some(artifact) = receipt.artifacts.iter().find(|item| {
            Uuid::parse_str(&item.asset_id).ok() == Some(asset_id)
                && image_extension(&item.media_type).is_some()
        }) else {
            return Ok(None);
        };
        let Some(source_path) =
            image_asset_path(&self.data_dir, job_id, asset_id, &artifact.media_type)
        else {
            return Err(GalleryError::NotFound);
        };
        if !file_is_readable(&source_path) {
            return Err(GalleryError::NotFound);
        }

        let _guard = self.thumbnail_lock.lock().map_err(|_| GalleryError::Lock)?;
        let cache_path = self
            .data_dir
            .join("gallery-thumbnails")
            .join("image")
            .join(format!("{job_id}-{asset_id}.png"));
        if let Some(bytes) = read_thumbnail_cache(&cache_path)? {
            if valid_image_thumbnail(&bytes) {
                return Ok(Some(GalleryThumbnail {
                    media_type: "image/png",
                    bytes,
                }));
            }
            let _ = fs::remove_file(&cache_path);
        }
        let source = read_bounded_file(&source_path)?;
        let bytes = make_image_thumbnail(&source, &artifact.media_type)?;
        write_thumbnail_cache(&cache_path, &bytes)?;
        Ok(Some(GalleryThumbnail {
            media_type: "image/png",
            bytes,
        }))
    }
}

pub(crate) fn read_thumbnail_cache(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value)
            if !value.file_type().is_symlink()
                && value.is_file()
                && value.len() > 0
                && value.len() <= MAX_THUMBNAIL_BYTES as u64 =>
        {
            value
        }
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_THUMBNAIL_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub(crate) fn write_thumbnail_cache(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "thumbnail output exceeds its limit",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "thumbnail cache path is invalid",
        )
    })?;
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "thumbnail cache path is invalid",
            )
        })?;
    let temporary = parent.join(format!("{name}.{}.tmp", Uuid::new_v4()));
    let result = (|| {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() || metadata.is_file() => {
                fs::remove_file(path)?
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "thumbnail cache target is not a file",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn image_extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

fn image_asset_path(
    data_dir: &Path,
    job_id: Uuid,
    asset_id: Uuid,
    media_type: &str,
) -> Option<PathBuf> {
    let extension = image_extension(media_type)?;
    let data_root = data_dir.canonicalize().ok()?;
    let expected_root = data_root.join("assets").join(job_id.to_string());
    let candidate = expected_root.join(format!("{asset_id}.{extension}"));
    let metadata = fs::symlink_metadata(&candidate).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let canonical = candidate.canonicalize().ok()?;
    canonical.starts_with(&expected_root).then_some(canonical)
}

fn file_is_readable(path: &Path) -> bool {
    File::open(path)
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn read_bounded_file(path: &Path) -> Result<Vec<u8>, GalleryError> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(GalleryError::NotFound);
    }
    if metadata.len() > MAX_IMAGE_SOURCE_BYTES {
        return Err(GalleryError::ImageTooLarge);
    }
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_IMAGE_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Err(GalleryError::NotFound);
    }
    if bytes.len() as u64 > MAX_IMAGE_SOURCE_BYTES {
        return Err(GalleryError::ImageTooLarge);
    }
    Ok(bytes)
}

fn valid_image_thumbnail(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
        return false;
    }
    let mut reader = match image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
        Ok(value) if value.format() == Some(image::ImageFormat::Png) => value,
        _ => return false,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(THUMBNAIL_EDGE);
    limits.max_image_height = Some(THUMBNAIL_EDGE);
    limits.max_alloc = Some(2 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
}

fn make_image_thumbnail(source: &[u8], media_type: &str) -> Result<Vec<u8>, GalleryError> {
    let expected_format = match media_type {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/webp" => image::ImageFormat::WebP,
        "image/gif" => image::ImageFormat::Gif,
        _ => return Err(GalleryError::InvalidImage),
    };
    let mut reader = image::ImageReader::new(Cursor::new(source))
        .with_guessed_format()
        .map_err(|_| GalleryError::InvalidImage)?;
    if reader.format() != Some(expected_format) {
        return Err(GalleryError::InvalidImage);
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| GalleryError::InvalidImage)?;
    let (width, height) = decoded.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(GalleryError::ImageTooLarge);
    }
    let thumbnail = decoded.thumbnail(THUMBNAIL_EDGE, THUMBNAIL_EDGE);
    let mut output = Cursor::new(Vec::new());
    thumbnail
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|_| GalleryError::InvalidImage)?;
    let bytes = output.into_inner();
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err(GalleryError::ImageTooLarge);
    }
    Ok(bytes)
}

fn completion_millis(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.timestamp_millis())
        .unwrap_or(i64::MIN)
}

#[cfg(test)]
mod tests {
    use super::super::video_service::VideoConfig;
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};
    use rusqlite::{Connection, params};
    use studio_api::{ArtifactRef, JobReceipt};

    fn test_receipt(
        job_id: Uuid,
        asset_id: Uuid,
        state: JobState,
        completed_at: &str,
        media_type: &str,
    ) -> JobReceipt {
        JobReceipt {
            request_id: Uuid::new_v4(),
            job_id,
            state,
            created_at: "2025-01-01T00:00:00Z".into(),
            updated_at: completed_at.into(),
            progress_percent: Some(100),
            error: None,
            artifacts: vec![ArtifactRef {
                asset_id: asset_id.to_string(),
                media_type: media_type.into(),
                bytes: 16,
                width: Some(2),
                height: Some(2),
            }],
        }
    }

    fn png() -> Vec<u8> {
        let image = RgbaImage::from_pixel(2, 2, Rgba([20, 80, 160, 255]));
        let mut output = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(image)
            .write_to(&mut output, image::ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    fn insert_image(core: &StudioCore, job_id: Uuid, asset_id: Uuid, completed_at: &str) {
        let receipt = test_receipt(
            job_id,
            asset_id,
            JobState::Succeeded,
            completed_at,
            "image/png",
        );
        let db = core.db.lock().unwrap();
        db.execute(
            "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'succeeded','{}',?3,?4,?4)",
            params![job_id.to_string(), receipt.request_id.to_string(), serde_json::to_string(&receipt).unwrap(), completed_at],
        ).unwrap();
        drop(db);
        let directory = core.data_dir.join("assets").join(job_id.to_string());
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(format!("{asset_id}.png")), png()).unwrap();
    }

    #[test]
    fn recent_gallery_merges_two_images_and_video_by_completion_time() {
        let directory = std::env::temp_dir().join(format!("studio-gallery-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let old_job = Uuid::new_v4();
        let old_asset = Uuid::new_v4();
        let new_job = Uuid::new_v4();
        let new_asset = Uuid::new_v4();
        insert_image(&core, old_job, old_asset, "2025-01-01T00:00:00Z");
        insert_image(&core, new_job, new_asset, "2025-01-03T00:00:00Z");

        let video = VideoService::open_at(&directory, VideoConfig::default()).unwrap();
        let video_job = Uuid::new_v4();
        let video_asset = Uuid::new_v4();
        let video_receipt = test_receipt(
            video_job,
            video_asset,
            JobState::Succeeded,
            "2025-01-02T00:00:00Z",
            "video/mp4",
        );
        let video_file = directory
            .join("video")
            .join("exports")
            .join(format!("{video_asset}.mp4"));
        fs::write(&video_file, b"synthetic video bytes").unwrap();
        let db = Connection::open(directory.join("studio.sqlite3")).unwrap();
        db.execute(
            "INSERT INTO video_assets(id,stored_name,file_name,extension,media_type,byte_len,duration_ms,kind,created_at) VALUES(?1,?2,'export.mp4','mp4','video/mp4',21,NULL,'export',?3)",
            params![video_asset.to_string(), format!("{video_asset}.mp4"), "2025-01-02T00:00:00Z"],
        ).unwrap();
        db.execute(
            "INSERT INTO video_export_jobs(id,request_id,project_id,format,state,receipt_json,created_at,updated_at) VALUES(?1,?2,'project','mp4','succeeded',?3,'2025-01-01T00:00:00Z','2025-01-02T00:00:00Z')",
            params![video_job.to_string(), video_receipt.request_id.to_string(), serde_json::to_string(&video_receipt).unwrap()],
        ).unwrap();
        drop(db);

        let gallery = core.gallery_recent(32, Some(&video)).unwrap();
        assert_eq!(
            gallery
                .items
                .iter()
                .map(|item| item.job_id)
                .collect::<Vec<_>>(),
            vec![new_job, video_job, old_job]
        );
        assert_eq!(core.gallery_recent(2, Some(&video)).unwrap().items.len(), 2);
        assert!(
            video
                .video_thumbnail_for_job(Uuid::new_v4(), video_asset)
                .unwrap()
                .is_none()
        );
        assert!(
            video
                .video_thumbnail_for_job(video_job, Uuid::new_v4())
                .unwrap()
                .is_none()
        );
        drop(video);
        drop(core);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn gallery_handles_empty_and_missing_video_tables_and_checks_asset_ownership() {
        let directory =
            std::env::temp_dir().join(format!("studio-gallery-empty-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        assert!(core.gallery_recent(12, None).unwrap().items.is_empty());
        let video = VideoService::open_at(&directory, VideoConfig::default()).unwrap();
        Connection::open(directory.join("studio.sqlite3"))
            .unwrap()
            .execute_batch("DROP TABLE video_export_jobs;")
            .unwrap();
        assert!(
            core.gallery_recent(12, Some(&video))
                .unwrap()
                .items
                .is_empty()
        );
        let job = Uuid::new_v4();
        let registered_asset = Uuid::new_v4();
        insert_image(&core, job, registered_asset, "2025-01-01T00:00:00Z");
        assert!(
            core.image_thumbnail(Uuid::new_v4(), registered_asset)
                .unwrap()
                .is_none()
        );
        assert!(core.image_thumbnail(job, Uuid::new_v4()).unwrap().is_none());
        let thumbnail = core
            .image_thumbnail(job, registered_asset)
            .unwrap()
            .unwrap();
        assert_eq!(thumbnail.media_type, "image/png");
        let decoded = image::load_from_memory(&thumbnail.bytes).unwrap();
        assert!(decoded.width() <= THUMBNAIL_EDGE && decoded.height() <= THUMBNAIL_EDGE);
        drop(video);
        drop(core);
        let _ = fs::remove_dir_all(directory);
    }
}
