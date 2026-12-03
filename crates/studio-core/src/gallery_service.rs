use chrono::DateTime;
use image::GenericImageView;
use rusqlite::OptionalExtension;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use studio_api::{
    GalleryItem, GalleryPageResponse, GalleryQuery, GalleryRecentResponse, JobReceipt, JobState,
};
use thiserror::Error;
use uuid::Uuid;

use super::StudioCore;
use super::video_service::{VideoService, VideoServiceError};

const MAX_IMAGE_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_IMAGE_ALLOC_BYTES: u64 = 96 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 24 * 1024 * 1024;
const THUMBNAIL_EDGE: u32 = 320;
/// 预览用的边长上限。网格 320 就够（48 张也就几 MB），
/// 但中央预览要显示到 600–900 逻辑像素，320 放大必然糊。
const PREVIEW_EDGE_MAX: u32 = 1600;
pub(crate) const MAX_THUMBNAIL_BYTES: usize = 512 * 1024;
/// 预览大图（edge > 320，如 768 / 1280）PNG 很容易超过 512 KiB，单独放宽上限到 4 MiB。
const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
/// 视频缩略图 FFmpeg 单次抽帧最长等待时间，超时强杀防止永久锁死 `thumbnail_lock`。
const VIDEO_THUMBNAIL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
/// 视频缩略图 FFmpeg stderr 采集上限。
const VIDEO_THUMBNAIL_STDERR_LIMIT: usize = 64 * 1024;

fn max_bytes_for_edge(edge: u32) -> usize {
    if edge <= THUMBNAIL_EDGE {
        MAX_THUMBNAIL_BYTES
    } else {
        MAX_PREVIEW_BYTES
    }
}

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

/// 一批作品打成的 ZIP。
#[derive(Debug, Clone)]
pub struct GalleryBundle {
    /// 整个 ZIP 的字节（Store 模式，未压缩 —— 图片本身已压过）。
    pub bytes: Vec<u8>,
    /// 真的打进去几张。
    pub included: usize,
    /// 没打进去的（文件找不到 / 状态不是 succeeded）。
    ///
    /// 单独回报而不是静默跳过：用户选了 20 张只拿到 19 张时，他有权知道少了哪一张。
    pub skipped: Vec<String>,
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
                "SELECT id,receipt_json,payload_json FROM jobs WHERE state='succeeded' ORDER BY updated_at DESC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        let mut items = Vec::new();
        for (stored_job_id, encoded, payload) in rows {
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
                    prompt: payload.as_deref().and_then(gallery_prompt_of),
                    model: payload.as_deref().and_then(gallery_model_of),
                    favorite: false,
                });
            }
        }

        if let Some(video) = video {
            items.extend(video.recent_export_gallery_items()?);
        }
        sort_gallery(&mut items);
        items.truncate(limit);
        Ok(GalleryRecentResponse { items })
    }

    /// 图库分页查询：在全部作品上做筛选，再按游标切页。
    ///
    /// 为什么不用 SQL 的 LIMIT/OFFSET 直接分页：作品是从 jobs 的 receipt_json
    /// 里解析出来的，一条 job 可能产出多张图，行数与作品数对不上；
    /// 而且要做提示词检索 —— 那也在 JSON 里。所以先在内存里收敛成作品列表再切页。
    /// 现在的数据量（几百到几千）这么做完全够，真到瓶颈时再给 assets 建表。
    pub fn gallery_page(
        &self,
        query: &GalleryQuery,
        video: Option<&VideoService>,
    ) -> Result<GalleryPageResponse, GalleryError> {
        let limit = query.limit.unwrap_or(48).clamp(1, 96);
        let mut items = self.gallery_all(video)?;

        // 媒体类型筛选：逗号分隔，允许 image/video/gif 与具体 mime 前缀
        if let Some(media) = query.media.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            let wanted: Vec<String> = media
                .split(',')
                .map(|piece| piece.trim().to_ascii_lowercase())
                .filter(|piece| !piece.is_empty())
                .collect();
            items.retain(|item| {
                let actual = item.media_type.to_ascii_lowercase();
                wanted.iter().any(|want| {
                    actual == *want
                        || actual.starts_with(&format!("{want}/"))
                        || (want == "image" && actual.starts_with("image/"))
                        || (want == "video" && actual.starts_with("video/"))
                })
            });
        }

        // 关键词：命中提示词或模型名即保留
        if let Some(needle) = query.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            let needle = needle.to_lowercase();
            items.retain(|item| {
                item.prompt.as_deref().map(|p| p.to_lowercase().contains(&needle)).unwrap_or(false)
                    || item.model.as_deref().map(|m| m.to_lowercase().contains(&needle)).unwrap_or(false)
            });
        }

        // 按模型/工作流**精确**筛选 —— 「继承丹房分类」就落在这里。
        // 丹房生成时 workflowId 会被 gallery_model_of 收进 model 字段，
        // 所以选「danfang」就等于「只看丹房出的图」，与云端模型天然分开。
        if let Some(model) = query.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            items.retain(|item| item.model.as_deref() == Some(model));
        }

        // 收藏筛选
        match query.favorite.as_deref().map(str::trim) {
            Some("yes") => items.retain(|item| item.favorite),
            Some("no") => items.retain(|item| !item.favorite),
            _ => {}
        }

        let total = items.len();
        // 游标 = 上一页最后一条的 (created_at, job_id, asset_id)，避免同一毫秒内的抖动
        let start = match query.cursor.as_deref().filter(|c| !c.is_empty()) {
            Some(cursor) => items
                .iter()
                .position(|item| item.created_at == cursor)
                .map(|index| index + 1)
                .unwrap_or(0),
            None => 0,
        };
        let page: Vec<GalleryItem> = items.into_iter().skip(start).take(limit).collect();
        let next_cursor = if page.len() == limit {
            page.last().map(|item| item.created_at.clone())
        } else {
            None
        };
        Ok(GalleryPageResponse { items: page, next_cursor, total })
    }

    /// 全部作品（含校验过的文件存在性），按时间倒序。
    fn gallery_all(&self, video: Option<&VideoService>) -> Result<Vec<GalleryItem>, GalleryError> {
        let rows = {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            let mut statement = db.prepare(
                "SELECT id,receipt_json,payload_json FROM jobs WHERE state='succeeded' ORDER BY updated_at DESC",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let favorites = self.favorite_assets()?;
        let mut items = Vec::new();
        for (stored_job_id, encoded, payload) in rows {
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
                    prompt: payload.as_deref().and_then(gallery_prompt_of),
                    model: payload.as_deref().and_then(gallery_model_of),
                    favorite: favorites.contains(&asset_id.to_string()),
                });
            }
        }
        if let Some(video) = video {
            items.extend(video.recent_export_gallery_items()?);
        }
        sort_gallery(&mut items);
        Ok(items)
    }

    /// 已收藏的 asset_id 集合。
    fn favorite_assets(&self) -> Result<std::collections::HashSet<String>, GalleryError> {
        let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
        let mut statement = db.prepare("SELECT asset_id FROM gallery_favorites")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<Result<std::collections::HashSet<_>, _>>()?)
    }

    /// 切换收藏状态，返回切换后的值。
    pub fn toggle_favorite(&self, asset_id: &str) -> Result<bool, GalleryError> {
        Uuid::parse_str(asset_id).map_err(|_| GalleryError::NotFound)?;
        let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
        let existing: Option<String> = db
            .query_row(
                "SELECT asset_id FROM gallery_favorites WHERE asset_id=?1",
                [asset_id],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            db.execute("DELETE FROM gallery_favorites WHERE asset_id=?1", [asset_id])?;
            Ok(false)
        } else {
            db.execute(
                "INSERT INTO gallery_favorites(asset_id,created_at) VALUES(?1,?2)",
                rusqlite::params![asset_id, chrono::Utc::now().to_rfc3339()],
            )?;
            Ok(true)
        }
    }

    /// 批量设置收藏状态。
    ///
    /// ★ 为什么是「设置」而不是「切换」：批量场景下用户选 10 张点「收藏」，
    ///   意图是「让它们都变成已收藏」。做成逐个 toggle 的话，其中本来就已收藏的几张
    ///   会被**取消** —— 那不是用户想要的，而且看起来像 bug。
    ///
    /// 返回每一张各自的归属，而不是一个「整体成功」。批量里混着无效 id 时，
    /// 糊成一个结果会让用户不知道到底哪几张没生效。
    pub fn set_favorites_batch(
        &self,
        asset_ids: &[String],
        favorite: bool,
    ) -> Result<(Vec<String>, Vec<String>), GalleryError> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut applied = Vec::new();
        let mut skipped = Vec::new();
        let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
        for asset_id in asset_ids {
            // 无效 id 单独记下来，不打断整批 —— 一次点击不该因为一条脏数据全废。
            if Uuid::parse_str(asset_id).is_err() {
                skipped.push(asset_id.clone());
                continue;
            }
            if favorite {
                db.execute(
                    "INSERT OR IGNORE INTO gallery_favorites(asset_id,created_at) VALUES(?1,?2)",
                    rusqlite::params![asset_id, now],
                )?;
            } else {
                db.execute("DELETE FROM gallery_favorites WHERE asset_id=?1", [asset_id])?;
            }
            applied.push(asset_id.clone());
        }
        Ok((applied, skipped))
    }

    pub fn image_thumbnail(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<GalleryThumbnail>, GalleryError> {
        self.image_thumbnail_sized(job_id, asset_id, THUMBNAIL_EDGE)
    }

    /// 带尺寸的缩略图：edge 夹到 320..=1600。网格传 320，预览传 1280。
    pub fn image_thumbnail_sized(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
        edge: u32,
    ) -> Result<Option<GalleryThumbnail>, GalleryError> {
        let edge = edge.clamp(THUMBNAIL_EDGE, PREVIEW_EDGE_MAX);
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
        let max_bytes = max_bytes_for_edge(edge);
        let cache_name = if edge == THUMBNAIL_EDGE {
            format!("{job_id}-{asset_id}.png")
        } else {
            format!("{job_id}-{asset_id}-{edge}.png")
        };
        let cache_path = self
            .data_dir
            .join("gallery-thumbnails")
            .join("image")
            .join(cache_name);
        if let Some(bytes) = read_thumbnail_cache_bounded(&cache_path, max_bytes)? {
            if valid_image_thumbnail_for(&bytes, edge, max_bytes) {
                return Ok(Some(GalleryThumbnail {
                    media_type: "image/png",
                    bytes,
                }));
            }
            let _ = fs::remove_file(&cache_path);
        }
        let bytes = if artifact.media_type.starts_with("video/") {
            extract_video_thumbnail_png(&source_path, edge, max_bytes)?
        } else {
            let source = read_bounded_file(&source_path)?;
            make_image_thumbnail(&source, &artifact.media_type, edge, max_bytes)?
        };
        write_thumbnail_cache_bounded(&cache_path, &bytes, max_bytes)?;
        Ok(Some(GalleryThumbnail {
            media_type: "image/png",
            bytes,
        }))
    }

    /// 把若干作品打成 ZIP —— 图库「批量下载」的落点。
    ///
    /// 为什么在这里而不是 HTTP 层：取原图字节的路径（receipt → artifact →
    /// `image_asset_path` → `read_bounded_file`）是本模块的私事，HTTP 层
    /// 不该知道文件怎么找。ZIP 打包本身则是 `zip_bundle` 的事，这里只做「挑图 + 命名」。
    ///
    /// ★ 逐张失败不拖垮整包：选中的 20 张里有 1 张文件没了，用户该拿到 19 张，
    ///   而不是一个错误。跳过的条目单独记下来，调用方可以告诉他是哪几张。
    pub fn bundle_assets_zip(
        &self,
        targets: &[(Uuid, Uuid)],
    ) -> Result<GalleryBundle, GalleryError> {
        if targets.is_empty() {
            return Err(GalleryError::NotFound);
        }
        let mut writer = crate::zip_bundle::ZipWriter::new(Vec::new());
        let mut used_names: std::collections::HashMap<String, u32> =
            std::collections::HashMap::new();
        let mut included = 0usize;
        let mut skipped: Vec<String> = Vec::new();
        for (job_id, asset_id) in targets {
            let Some((bytes, media_type)) = self.original_asset_bytes(*job_id, *asset_id)? else {
                skipped.push(format!("{job_id}/{asset_id}"));
                continue;
            };
            let extension = image_extension(&media_type).unwrap_or("bin");
            // 文件名用「短 job 号-短 asset 号」：用户认得出是哪张，且天然不重名。
            let base = format!(
                "{}-{}",
                &job_id.to_string()[..8],
                &asset_id.to_string()[..8]
            );
            let mut name = format!("{base}.{extension}");
            // 真重名（理论上不会）时加序号，而不是静默覆盖 —— 覆盖会少一张图。
            if let Some(count) = used_names.get_mut(&name) {
                *count += 1;
                name = format!("{base}-{count}.{extension}");
            } else {
                used_names.insert(name.clone(), 0);
            }
            writer
                .add(&name, &bytes)
                .map_err(|_| GalleryError::NotFound)?;
            included += 1;
        }
        if included == 0 {
            return Err(GalleryError::NotFound);
        }
        // finish() 只负责把中央目录与 EOCD 写完（返回 ()），sink 要从 writer 取回。
        // 踩过：先写了 `writer.finish()?.into_inner()`，但 finish 返回的是 ()，没法链式取。
        writer.finish().map_err(|_| GalleryError::NotFound)?;
        let bytes = writer.into_inner();
        Ok(GalleryBundle {
            bytes,
            included,
            skipped,
        })
    }

    /// 删除一张作品。
    ///
    /// 为什么必须有：图库里攒了一批废稿却删不掉，是**用户能天天碰到**的痛点。
    /// 而 dsh-image-gen 有这个路由，我们没有 —— 这是功能缺口，不是「锦上添花」。
    ///
    /// 做三件事，缺一不可：
    ///   ① 从 job 的 artifacts 里摘掉这一条（否则列表还在，点开 404）
    ///   ② 删原图文件
    ///   ③ 删缩略图缓存（否则下次同 id 会读到旧图）
    ///
    /// 返回「是否真的删了」：已经不存在时返回 false，而不是报错 —— 重复删除
    /// 是用户双击的结果，不该变成一个红字。
    pub fn delete_asset(&self, job_id: Uuid, asset_id: Uuid) -> Result<bool, GalleryError> {
        let encoded = {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            db.query_row(
                "SELECT receipt_json FROM jobs WHERE id=?1",
                [job_id.to_string()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        };
        let Some(encoded) = encoded else {
            return Ok(false);
        };
        let mut receipt: JobReceipt = serde_json::from_str(&encoded)?;
        let before = receipt.artifacts.len();
        let mut removed_media: Option<String> = None;
        receipt.artifacts.retain(|item| {
            let matches = Uuid::parse_str(&item.asset_id).ok() == Some(asset_id);
            if matches {
                removed_media = Some(item.media_type.clone());
            }
            !matches
        });
        if receipt.artifacts.len() == before {
            // 本来就不在：不算错误，但也不再动文件。
            return Ok(false);
        }
        // ① 先改数据库：即使后面删文件失败，列表也不会留下「点开 404」的条目。
        {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            let updated = serde_json::to_string(&receipt)?;
            db.execute(
                "UPDATE jobs SET receipt_json=?1 WHERE id=?2",
                rusqlite::params![updated, job_id.to_string()],
            )?;
        }
        // ② 删原图。用与读取同一套路径校验，不让删除跑到 assets 目录外。
        if let Some(media_type) = removed_media {
            if let Some(path) = image_asset_path(&self.data_dir, job_id, asset_id, &media_type) {
                let _ = fs::remove_file(&path);
            }
        }
        // ③ 删缩略图缓存（两种尺寸共用同一个文件名，只删一次即可）。
        let cache_path = self
            .data_dir
            .join("gallery-thumbnails")
            .join("image")
            .join(format!("{job_id}-{asset_id}.png"));
        let _ = fs::remove_file(&cache_path);
        Ok(true)
    }

    /// 定位某件作品的原文件路径与媒体类型（不把大文件一次性读进内存）。
    pub(crate) fn original_asset_file(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<(PathBuf, String)>, GalleryError> {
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
        let Some(path) = image_asset_path(&self.data_dir, job_id, asset_id, &artifact.media_type)
        else {
            return Ok(None);
        };
        if !file_is_readable(&path) {
            return Ok(None);
        }
        Ok(Some((path, artifact.media_type.clone())))
    }

    /// 兜底定位 `video_export_jobs` 中已完成的视频导出文件路径（与 `jobs` 共用 SQLite 库）。
    pub(crate) fn original_video_export_file(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<(PathBuf, String)>, GalleryError> {
        let encoded = {
            let db = self.db.lock().map_err(|_| GalleryError::Lock)?;
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='video_export_jobs')",
                [],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            db.query_row(
                "SELECT receipt_json FROM video_export_jobs WHERE id=?1 AND state='succeeded'",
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
                && matches!(item.media_type.as_str(), "video/mp4" | "video/webm")
        }) else {
            return Ok(None);
        };
        let Some(extension) = image_extension(&artifact.media_type) else {
            return Ok(None);
        };
        let Ok(data_root) = self.data_dir.canonicalize() else {
            return Ok(None);
        };
        let Ok(expected_root) = data_root.join("video").join("exports").canonicalize() else {
            return Ok(None);
        };
        if !expected_root.starts_with(&data_root) {
            return Ok(None);
        }
        let candidate = expected_root.join(format!("{asset_id}.{extension}"));
        let Ok(metadata) = fs::symlink_metadata(&candidate) else {
            return Ok(None);
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Ok(None);
        }
        let Ok(canonical) = candidate.canonicalize() else {
            return Ok(None);
        };
        if !canonical.starts_with(&expected_root) || !file_is_readable(&canonical) {
            return Ok(None);
        }
        Ok(Some((canonical, artifact.media_type.clone())))
    }

    /// 取某张作品的**原图**字节（不是缩略图）。
    /// ★ `pub(crate)`：`save_asset_to_workspace` 要用它取原图字节。
    ///   不改成 pub 对外暴露 —— 那是给 HTTP 层开的口子，不该为了内部复用而开。
    pub(crate) fn original_asset_bytes(
        &self,
        job_id: Uuid,
        asset_id: Uuid,
    ) -> Result<Option<(Vec<u8>, String)>, GalleryError> {
        let Some((path, media_type)) = self.original_asset_file(job_id, asset_id)? else {
            return Ok(None);
        };
        Ok(Some((read_bounded_file(&path)?, media_type)))
    }
}

pub(crate) fn read_thumbnail_cache(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_thumbnail_cache_bounded(path, MAX_THUMBNAIL_BYTES)
}

fn read_thumbnail_cache_bounded(path: &Path, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value)
            if !value.file_type().is_symlink()
                && value.is_file()
                && value.len() > 0
                && value.len() <= max_bytes as u64 =>
        {
            value
        }
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Ok(None);
    }
    Ok(Some(bytes))
}

pub(crate) fn write_thumbnail_cache(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_thumbnail_cache_bounded(path, bytes, MAX_THUMBNAIL_BYTES)
}

fn write_thumbnail_cache_bounded(path: &Path, bytes: &[u8], max_bytes: usize) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > max_bytes {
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
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        _ => None,
    }
}

fn read_pipe_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let capture_limit = max_bytes.saturating_add(1);
    let mut captured = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let remaining = capture_limit.saturating_sub(captured.len());
                if remaining > 0 {
                    captured.extend_from_slice(&buffer[..read.min(remaining)]);
                }
            }
        }
    }
    captured
}

fn extract_video_thumbnail_png(
    path: &Path,
    edge: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, GalleryError> {
    let ffmpeg = std::env::var_os("STUDIO_FFMPEG")
        .or_else(|| std::env::var_os("FFMPEG_PATH"))
        .unwrap_or_else(|| std::ffi::OsString::from("ffmpeg"));
    let scale = format!("scale={edge}:{edge}:force_original_aspect_ratio=decrease");
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file,crypto,data",
        "-ss",
        "0.2",
        "-i",
    ])
    .arg(path)
    .args([
        "-frames:v",
        "1",
        "-vf",
        &scale,
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "pipe:1",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    crate::video_hw::apply_no_window(&mut cmd);

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            GalleryError::Video(VideoServiceError::ToolUnavailable)
        } else {
            GalleryError::Io(err)
        }
    })?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GalleryError::Video(VideoServiceError::ToolUnavailable));
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GalleryError::Video(VideoServiceError::ToolUnavailable));
    };

    let stdout_reader = std::thread::spawn(move || read_pipe_bounded(stdout, max_bytes));
    let stderr_reader =
        std::thread::spawn(move || read_pipe_bounded(stderr, VIDEO_THUMBNAIL_STDERR_LIMIT));

    let deadline = std::time::Instant::now() + VIDEO_THUMBNAIL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(GalleryError::Video(VideoServiceError::ToolTimeout));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(GalleryError::Io(err));
            }
        }
    };

    let stdout_bytes = stdout_reader.join().unwrap_or_default();
    let stderr_bytes = stderr_reader.join().unwrap_or_default();

    if !status.success() {
        let code = status.code().unwrap_or(-1);
        let tail = String::from_utf8_lossy(&stderr_bytes)
            .trim()
            .replace(['\r', '\n'], " ");
        let detail = if tail.is_empty() {
            format!("exit code {code}")
        } else {
            format!("exit code {code}: {tail}")
        };
        return Err(GalleryError::Video(VideoServiceError::ToolFailed(detail)));
    }
    if stdout_bytes.is_empty() {
        return Err(GalleryError::Video(VideoServiceError::EmptyOutput));
    }
    if stdout_bytes.len() > max_bytes {
        return Err(GalleryError::ImageTooLarge);
    }
    Ok(stdout_bytes)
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

fn valid_image_thumbnail_for(bytes: &[u8], edge: u32, max_bytes: usize) -> bool {
    if bytes.is_empty() || bytes.len() > max_bytes {
        return false;
    }
    let mut reader = match image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
        Ok(value) if value.format() == Some(image::ImageFormat::Png) => value,
        _ => return false,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(edge);
    limits.max_image_height = Some(edge);
    limits.max_alloc = Some((u64::from(edge) * u64::from(edge) * 8).max(2 * 1024 * 1024));
    reader.limits(limits);
    reader.decode().is_ok()
}

fn make_image_thumbnail(
    source: &[u8],
    media_type: &str,
    edge: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, GalleryError> {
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
    let thumbnail = decoded.thumbnail(edge, edge);
    let mut output = Cursor::new(Vec::new());
    thumbnail
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|_| GalleryError::InvalidImage)?;
    let bytes = output.into_inner();
    if bytes.len() > max_bytes {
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
                saved_to: None,
                save_error: None,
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

    /// 批量收藏是「设置」不是「切换」：已收藏的再批量收藏，仍然是已收藏。
    ///
    /// 锁这条是因为做成 toggle 会**取消**那些本来已收藏的 —— 用户点「收藏」，
    /// 结果一半变未收藏，看起来像 bug 且不可预期。
    #[test]
    fn batch_favorite_sets_the_state_instead_of_flipping_it() {
        let directory =
            std::env::temp_dir().join(format!("studio-gallery-batch-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        insert_image(&core, Uuid::new_v4(), first, "2026-11-30T10:00:00Z");
        insert_image(&core, Uuid::new_v4(), second, "2026-11-30T10:01:00Z");

        // 先把第一张单独收藏起来，模拟「用户之前已经收过一张」。
        assert!(core.toggle_favorite(&first.to_string()).unwrap());

        let ids = vec![first.to_string(), second.to_string()];
        let (applied, skipped) = core.set_favorites_batch(&ids, true).unwrap();
        assert_eq!(applied.len(), 2);
        assert!(skipped.is_empty());

        // 两张都该是已收藏 —— 第一张**不能**因为「已经是收藏」而被翻成未收藏。
        let db = core.db.lock().unwrap();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM gallery_favorites", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2, "批量收藏应当让两张都处于已收藏状态");
        drop(db);

        // 再批量取消，两张都该清掉。
        let (applied, _) = core.set_favorites_batch(&ids, false).unwrap();
        assert_eq!(applied.len(), 2);
        let db = core.db.lock().unwrap();
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM gallery_favorites", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "批量取消应当清空");
        drop(db);
        std::fs::remove_dir_all(directory).ok();
    }

    /// 删除作品：文件、列表条目、缩略图缓存三样都要跟着走。
    ///
    /// 锁这条是因为「删了但列表还在」和「列表没了但文件还在」都是用户能看见的坏状态，
    /// 前者点开 404，后者悄悄占着磁盘。
    #[test]
    fn deleting_an_asset_removes_the_file_and_the_listing_entry() {
        let directory =
            std::env::temp_dir().join(format!("studio-gallery-delete-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let job = Uuid::new_v4();
        let asset = Uuid::new_v4();
        insert_image(&core, job, asset, "2026-12-01T00:00:00Z");

        // insert_image 应当同时写了原图；先确认它在，否则这条测试从一开始就没测到东西。
        let path = image_asset_path(&core.data_dir, job, asset, "image/png")
            .expect("原图路径应当能算出来");
        assert!(path.is_file(), "准备阶段：原图应当在磁盘上");

        assert!(core.delete_asset(job, asset).unwrap(), "第一次删除应当真的删掉");
        assert!(!path.exists(), "原图文件必须被删掉");

        // 列表里也不该再有它 —— 否则界面会留一个点开 404 的卡片。
        let query = GalleryQuery {
            limit: Some(10),
            ..Default::default()
        };
        let page = core.gallery_page(&query, None).unwrap();
        assert!(
            page.items.iter().all(|item| item.asset_id != asset),
            "删除后列表里不该再有这张"
        );

        // 再删一次：返回 false 而不是报错 —— 双击删除不该弹红字。
        assert!(!core.delete_asset(job, asset).unwrap(), "重复删除应当安静地返回 false");
        std::fs::remove_dir_all(directory).ok();
    }

    /// 一条脏 id 不该让整批失败；它要被单独列出来。
    #[test]
    fn batch_favorite_reports_invalid_ids_without_dropping_the_batch() {
        let directory =
            std::env::temp_dir().join(format!("studio-gallery-batch-bad-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let good = Uuid::new_v4();
        insert_image(&core, Uuid::new_v4(), good, "2026-11-30T10:00:00Z");
        let ids = vec![good.to_string(), "not-a-uuid".to_string()];
        let (applied, skipped) = core.set_favorites_batch(&ids, true).unwrap();
        assert_eq!(applied, vec![good.to_string()], "合法的那条要生效");
        assert_eq!(skipped, vec!["not-a-uuid".to_string()], "脏 id 要被列出来");
        std::fs::remove_dir_all(directory).ok();
    }

    #[test]
    fn gallery_page_surfaces_prompt_and_model_from_payload() {
        let directory = std::env::temp_dir().join(format!("studio-gallery-prompt-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let job = Uuid::new_v4();
        let asset = Uuid::new_v4();
        insert_image(&core, job, asset, "2025-03-01T00:00:00Z");
        // 覆盖 payload：真实链路里 prompt/model 就存在这一列
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "UPDATE jobs SET payload_json=?1 WHERE id=?2",
                params![
                    serde_json::json!({"prompt": "一只在窗边的猫", "model": "gpt-image-2.6-sunburst"}).to_string(),
                    job.to_string()
                ],
            )
            .unwrap();
        }
        let page = core.gallery_page(&GalleryQuery::default(), None).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].prompt.as_deref(), Some("一只在窗边的猫"));
        assert_eq!(page.items[0].model.as_deref(), Some("gpt-image-2.6-sunburst"));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn every_seeded_asset_can_produce_a_thumbnail() {
        let directory = std::env::temp_dir().join(format!("studio-gallery-thumb-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let mut seeded = Vec::new();
        for day in 1..=5 {
            let job = Uuid::new_v4();
            let asset = Uuid::new_v4();
            insert_image(&core, job, asset, &format!("2025-02-0{day}T00:00:00Z"));
            seeded.push((job, asset));
        }
        // 每一张都必须能出缩略图；只要有一张拿不到，图库就会出现永远转圈的空格
        for (job, asset) in &seeded {
            let thumbnail = core.image_thumbnail(*job, *asset).unwrap();
            let thumbnail = thumbnail.unwrap_or_else(|| panic!("missing thumbnail for {asset}"));
            assert_eq!(thumbnail.media_type, "image/png");
            assert!(!thumbnail.bytes.is_empty());
        }
        // 分页拿到的条数必须与种子数量一致
        let page = core.gallery_page(&GalleryQuery { limit: Some(48), ..Default::default() }, None).unwrap();
        assert_eq!(page.items.len(), 5);
        assert_eq!(page.total, 5);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn gallery_page_paginates_filters_and_toggles_favorites() {
        let directory = std::env::temp_dir().join(format!("studio-gallery-page-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        // 三张图，时间递增：01 / 02 / 03
        let mut assets = Vec::new();
        for day in 1..=3 {
            let job = Uuid::new_v4();
            let asset = Uuid::new_v4();
            insert_image(&core, job, asset, &format!("2025-01-0{day}T00:00:00Z"));
            assets.push(asset.to_string());
        }
        // 第一页只取 2 条：应拿到最新的两张（03 与 02），并给出下一页游标
        let first = core
            .gallery_page(&GalleryQuery { limit: Some(2), ..Default::default() }, None)
            .unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.total, 3);
        assert_eq!(first.items[0].created_at, "2025-01-03T00:00:00Z");
        let cursor = first.next_cursor.clone().expect("should expose next cursor");
        // 第二页用游标续取：只剩最早的一张，且不再给游标
        let second = core
            .gallery_page(&GalleryQuery { limit: Some(2), cursor: Some(cursor), ..Default::default() }, None)
            .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].created_at, "2025-01-01T00:00:00Z");
        assert!(second.next_cursor.is_none());
        // 类型筛选：只要 video 时应为空（这三张都是 image/png）
        let videos = core
            .gallery_page(&GalleryQuery { media: Some("video".into()), ..Default::default() }, None)
            .unwrap();
        assert!(videos.items.is_empty());
        // 收藏：切换后应能在 favorite=yes 过滤里查到，再切回则消失
        assert!(core.toggle_favorite(&assets[0]).unwrap());
        let favorites = core
            .gallery_page(&GalleryQuery { favorite: Some("yes".into()), ..Default::default() }, None)
            .unwrap();
        assert_eq!(favorites.items.len(), 1);
        assert_eq!(favorites.items[0].asset_id.to_string(), assets[0]);
        assert!(!core.toggle_favorite(&assets[0]).unwrap());
        let none_left = core
            .gallery_page(&GalleryQuery { favorite: Some("yes".into()), ..Default::default() }, None)
            .unwrap();
        assert!(none_left.items.is_empty());
        // 关键词：payload 为 {} 时没有提示词可匹配，搜索结果应为空
        let searched = core
            .gallery_page(&GalleryQuery { query: Some("不存在的词".into()), ..Default::default() }, None)
            .unwrap();
        assert!(searched.items.is_empty());
        let _ = fs::remove_dir_all(&directory);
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
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn save_job_persists_unquoted_state_and_open_migrates_legacy_quoted_rows() {
        let directory = std::env::temp_dir().join(format!("studio-gallery-state-{}", Uuid::new_v4()));
        let core = StudioCore::open_at_for_test(&directory).unwrap();
        let job_id = Uuid::new_v4();
        let asset_id = Uuid::new_v4();
        let receipt = test_receipt(job_id, asset_id, JobState::Succeeded, "2026-12-02T10:00:00Z", "image/png");
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "INSERT INTO jobs(id,request_id,state,payload_json,receipt_json,created_at,updated_at) VALUES(?1,?2,'queued','{}',?3,?4,?4)",
                params![job_id.to_string(), receipt.request_id.to_string(), serde_json::to_string(&receipt).unwrap(), "2026-12-02T10:00:00Z"],
            ).unwrap();
        }
        core.save_job(&receipt).unwrap();
        let directory_asset = core.data_dir.join("assets").join(job_id.to_string());
        fs::create_dir_all(&directory_asset).unwrap();
        fs::write(directory_asset.join(format!("{asset_id}.png")), png()).unwrap();

        assert_eq!(core.gallery_recent(8, None).unwrap().items.len(), 1);
        assert!(core.image_thumbnail_sized(job_id, asset_id, 768).unwrap().is_some());

        // 模拟旧版写入 '"succeeded"' 脏状态，重开应自动清洗为 'succeeded'
        {
            let db = core.db.lock().unwrap();
            db.execute("UPDATE jobs SET state='\"succeeded\"' WHERE id=?1", [job_id.to_string()]).unwrap();
        }
        drop(core);
        let reopened = StudioCore::open_at_for_test(&directory).unwrap();
        assert_eq!(reopened.gallery_recent(8, None).unwrap().items.len(), 1);
        drop(reopened);
        let _ = fs::remove_dir_all(&directory);
    }
}

/// 从任务载荷里取提示词。字段名在不同路由下不一样，按出现顺序试探。
fn gallery_prompt_of(payload: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    for key in ["prompt", "text", "instructions"] {
        if let Some(text) = value.get(key).and_then(|v| v.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                return Some(text.to_owned());
            }
        }
    }
    None
}

/// 从任务载荷里取模型标识。
fn gallery_model_of(payload: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    for key in ["model", "modelId", "workflowId"] {
        if let Some(text) = value.get(key).and_then(|v| v.as_str()) {
            let text = text.trim();
            if !text.is_empty() {
                return Some(text.to_owned());
            }
        }
    }
    None
}

/// 作品排序：时间倒序，同刻用 id 兜底，保证分页游标稳定。
fn sort_gallery(items: &mut [GalleryItem]) {
    items.sort_by(|left, right| {
        completion_millis(&right.created_at)
            .cmp(&completion_millis(&left.created_at))
            .then_with(|| right.job_id.cmp(&left.job_id))
            .then_with(|| right.asset_id.cmp(&left.asset_id))
    });
}