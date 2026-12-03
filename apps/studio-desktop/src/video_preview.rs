//! 纯 Rust 独立 60fps 视频预览帧环缓存引擎。
//!
//! 设计目标：
//! - 彻底脱离单线程通用 `studio-api-worker-0`，拥有独立后台解码线程 `studio-video-preview`；
//! - 切工程或 `updated_at` 变更时自动释放旧 GPU `TextureHandle`（零显存泄漏）并批量预热 `preview/strip`；
//! - 后台线程完成 Base64 解码 + `image::load_from_memory` 转 RGBA8 `egui::ColorImage`，逐帧流式回传 UI 线程；
//! - 单帧拖动兜底请求采用「Latest-Wins 去抖覆盖 + 高优先级插队」，绝不积压；
//! - UI 线程每帧最多上传 8 张纹理到 GPU，防止单帧上传尖峰掉帧；
//! - 静态图片段独立缓存高清 GPU 纹理，支撑 60fps GPU Ken Burns 零开销运镜。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Cursor, Read};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use reqwest::Url;
use reqwest::blocking::Client;
use serde::Deserialize;

use crate::api::CredentialProvider;

// ─────────────────────────────── 引擎默认参数与安全限额 ───────────────────────────────

/// 批量预览帧条默认采样帧率（12fps 足以在拖动与播放中保持顺滑且体积可控）。
pub const DEFAULT_STRIP_FPS: u32 = 12;
/// 批量预览帧条默认长边像素。
pub const DEFAULT_STRIP_EDGE: u32 = 480;
/// 批量预览帧条单次最大采样帧数。
pub const DEFAULT_STRIP_MAX_FRAMES: u32 = 180;
/// 单帧兜底预览默认长边像素。
pub const DEFAULT_SINGLE_FRAME_EDGE: u32 = 720;

/// GPU 纹理帧环缓存最大帧数（超出按 LRU + 最远距离淘汰，防止显存膨胀）。
pub const MAX_VIDEO_FRAMES: usize = 240;
/// 静图片段高清 GPU 纹理缓存上限。
pub const MAX_IMAGE_CLIPS: usize = 128;
/// 每帧 `poll()` 最多向 GPU 上传的纹理张数，避免单帧上传尖峰卡顿。
pub const MAX_UPLOADS_PER_POLL: usize = 8;

/// 查帧精确命中容差（ms）：距离 <= 250ms 视为精确帧，否则兜底最近帧防止黑屏闪烁。
pub const EXACT_FRAME_TOLERANCE_MS: u64 = 250;
/// 拖动按需单帧请求的缓存命中容差（ms）：距离 <= 120ms 直接复用本地缓存，不发网络请求。
pub const SCRUB_CACHE_HIT_TOLERANCE_MS: u64 = 120;
/// 拖动单帧请求最小节流间隔（ms）。
pub const SCRUB_MIN_INTERVAL_MS: u64 = 60;
/// 停留在同一时间点时的单帧去重冷却期（ms），防止鼠标静止时反复请求同一未返回时间点。
const SCRUB_SAME_TARGET_COOLDOWN_MS: u64 = 500;

/// HTTP 与解码安全限额（与 `api.rs` 安全基线对齐）。
const MAX_STRIP_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SINGLE_FRAME_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DECODE_DIM: u32 = 4096;
const MAX_DECODE_PIXELS: u64 = 8 * 1024 * 1024;
const VIDEO_FRAME_MAX_W: u32 = 960;
const VIDEO_FRAME_MAX_H: u32 = 540;
const IMAGE_CLIP_MAX_EDGE: u32 = 1280;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const STRIP_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const SINGLE_FRAME_TIMEOUT: Duration = Duration::from_secs(12);

// ─────────────────────────────── Core Strip 协议模型 ───────────────────────────────

/// Core `GET /api/v1/video/projects/{project_id}/preview/strip` 的 `data` 载荷。
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStripResponse {
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub total_duration_ms: u64,
    #[serde(default)]
    pub fps: u32,
    #[serde(default)]
    pub edge: u32,
    #[serde(default)]
    pub frames: Vec<PreviewStripFrame>,
    #[serde(default)]
    pub image_clips: Vec<PreviewImageClip>,
}

/// 批量帧条中的单个视频时间轴采样帧。
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewStripFrame {
    #[serde(default)]
    pub t_ms: u64,
    #[serde(default)]
    pub clip_id: String,
    #[serde(default)]
    pub jpeg_base64: String,
}

/// 批量帧条中的静态图片段高清底图，供前端 60fps GPU Ken Burns 运镜。
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewImageClip {
    #[serde(default)]
    pub clip_id: String,
    #[serde(default)]
    pub media_id: String,
    #[serde(default)]
    pub start_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub ken_burns: String,
    #[serde(default)]
    pub jpeg_base64: String,
}

/// 监视器角落徽章所需的缓存实时统计信息。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewCacheStats {
    pub cached_video_frames: usize,
    pub cached_image_clips: usize,
    pub strip_loading: bool,
    pub strip_ready: bool,
    pub pending_uploads: usize,
    pub total_duration_ms: u64,
    pub strip_fps: u32,
}

// ─────────────────────────────── 后台线程命令与事件 ───────────────────────────────

/// 发送给独立预览工作线程的指令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewCmd {
    /// 一次性拉取整个工程的 `preview/strip` 并在后台分帧解码回传。
    PrefetchStrip {
        origin: String,
        project_id: String,
        updated_at: String,
        fps: u32,
        edge: u32,
    },
    /// 拉取单个时间点的兜底帧（Latest-Wins 覆盖，绝不积压）。
    FetchSingleFrame {
        origin: String,
        project_id: String,
        at_ms: u64,
    },
    /// 优雅退出后台解码线程。
    Shutdown,
}

/// 后台工作线程发回 UI 线程的解码结果与状态事件。
enum PreviewEvent {
    VideoFrame {
        epoch: u64,
        t_ms: u64,
        image: ColorImage,
        high_priority: bool,
    },
    ImageClip {
        epoch: u64,
        clip_id: String,
        image: ColorImage,
    },
    StripCompleted {
        epoch: u64,
        total_duration_ms: u64,
        fps: u32,
    },
    StripFailed {
        epoch: u64,
        error: String,
    },
    SingleFrameFailed {
        epoch: u64,
        at_ms: u64,
        error: String,
    },
}

/// 后台工作线程内部「Latest-Wins」双槽信箱。
///
/// - `pending_strip` 与 `pending_single` 均只保留最新一次请求；
/// - 当正在解码 180 帧 strip 时，如有新 `pending_single` 到达可中途抢占插队，保证拖动零积压；
/// - `active_epoch` 推进后，正在进行的旧 strip 解码会在下一帧前立即中止。
#[derive(Default)]
struct WorkerMailbox {
    pending_strip: Option<(u64, StripJob)>,
    pending_single: Option<(u64, SingleFrameJob)>,
    shutdown: bool,
}

#[derive(Clone, Debug)]
struct StripJob {
    origin: String,
    project_id: String,
    fps: u32,
    edge: u32,
    max_frames: u32,
}

#[derive(Clone, Debug)]
struct SingleFrameJob {
    origin: String,
    project_id: String,
    at_ms: u64,
}

struct SharedWorkerState {
    mailbox: Mutex<WorkerMailbox>,
    wake: Condvar,
    active_epoch: AtomicU64,
    repaint_ctx: Mutex<Option<Context>>,
}

impl SharedWorkerState {
    fn new() -> Self {
        Self {
            mailbox: Mutex::new(WorkerMailbox::default()),
            wake: Condvar::new(),
            active_epoch: AtomicU64::new(1),
            repaint_ctx: Mutex::new(None),
        }
    }

    fn current_epoch(&self) -> u64 {
        self.active_epoch.load(Ordering::Acquire)
    }

    fn bump_epoch(&self) -> u64 {
        self.active_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn register_repaint_ctx(&self, ctx: &Context) {
        if let Ok(mut guard) = self.repaint_ctx.lock() {
            if guard.is_none() {
                *guard = Some(ctx.clone());
            }
        }
    }

    fn request_ui_repaint(&self) {
        if let Ok(guard) = self.repaint_ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    fn dispatch(&self, epoch: u64, cmd: PreviewCmd) {
        if let Ok(mut box_guard) = self.mailbox.lock() {
            match cmd {
                PreviewCmd::PrefetchStrip {
                    origin,
                    project_id,
                    updated_at: _,
                    fps,
                    edge,
                } => {
                    box_guard.pending_strip = Some((
                        epoch,
                        StripJob {
                            origin,
                            project_id,
                            fps: fps.clamp(1, 30),
                            edge: edge.clamp(160, 1080),
                            max_frames: DEFAULT_STRIP_MAX_FRAMES,
                        },
                    ));
                }
                PreviewCmd::FetchSingleFrame {
                    origin,
                    project_id,
                    at_ms,
                } => {
                    // Latest-Wins：直接覆盖旧的未执行单帧请求，绝不积压队列。
                    box_guard.pending_single = Some((
                        epoch,
                        SingleFrameJob {
                            origin,
                            project_id,
                            at_ms,
                        },
                    ));
                }
                PreviewCmd::Shutdown => {
                    box_guard.shutdown = true;
                    box_guard.pending_strip = None;
                    box_guard.pending_single = None;
                }
            }
            self.wake.notify_all();
        }
    }

    fn clear_pending_jobs(&self) {
        if let Ok(mut box_guard) = self.mailbox.lock() {
            box_guard.pending_strip = None;
            box_guard.pending_single = None;
        }
    }

    fn take_pending_single(&self, expected_epoch: u64) -> Option<SingleFrameJob> {
        let mut box_guard = self.mailbox.lock().ok()?;
        if box_guard.shutdown {
            return None;
        }
        match box_guard.pending_single.as_ref() {
            Some((job_epoch, _)) if *job_epoch == expected_epoch => {
                box_guard.pending_single.take().map(|(_, job)| job)
            }
            Some(_) => {
                // 过期单帧请求直接清理。
                box_guard.pending_single = None;
                None
            }
            None => None,
        }
    }

    fn is_cancelled(&self, epoch: u64) -> bool {
        if self.current_epoch() != epoch {
            return true;
        }
        self.mailbox
            .lock()
            .map(|guard| guard.shutdown)
            .unwrap_or(true)
    }
}

// ─────────────────────────────── 泛型帧环缓存结构（可脱离 GPU 单测） ───────────────────────────────

struct CachedFrame<T> {
    value: T,
    last_used: AtomicU64,
}

/// 基于 `BTreeMap<u64, CachedFrame<T>>` 的有序帧环存储。
///
/// - 查找：$O(\log N)$ 二分查找左右最近邻帧；
/// - 淘汰：超出 `max_frames` 时按 LRU（最小 `last_used`）优先、距离当前播放头最远次之自动驱逐。
struct FrameRingStore<T> {
    frames: BTreeMap<u64, CachedFrame<T>>,
    max_frames: usize,
    access_clock: AtomicU64,
    last_queried_ms: AtomicU64,
    has_queried: AtomicBool,
}

impl<T> FrameRingStore<T> {
    fn new(max_frames: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            max_frames: max_frames.max(1),
            access_clock: AtomicU64::new(0),
            last_queried_ms: AtomicU64::new(0),
            has_queried: AtomicBool::new(false),
        }
    }

    fn len(&self) -> usize {
        self.frames.len()
    }

    fn clear(&mut self) {
        self.frames.clear();
        self.has_queried.store(false, Ordering::Relaxed);
    }

    fn insert(&mut self, t_ms: u64, value: T) {
        let tick = self.access_clock.fetch_add(1, Ordering::Relaxed) + 1;
        self.frames.insert(
            t_ms,
            CachedFrame {
                value,
                last_used: AtomicU64::new(tick),
            },
        );
        while self.frames.len() > self.max_frames {
            let anchor_ms = if self.has_queried.load(Ordering::Relaxed) {
                self.last_queried_ms.load(Ordering::Relaxed)
            } else {
                t_ms
            };
            let victim = self
                .frames
                .iter()
                .filter(|(key, _)| **key != t_ms)
                .min_by(|(k_a, a), (k_b, b)| {
                    let used_a = a.last_used.load(Ordering::Relaxed);
                    let used_b = b.last_used.load(Ordering::Relaxed);
                    used_a
                        .cmp(&used_b)
                        .then_with(|| k_b.abs_diff(anchor_ms).cmp(&k_a.abs_diff(anchor_ms)))
                })
                .map(|(key, _)| *key);
            if let Some(victim_key) = victim {
                self.frames.remove(&victim_key);
            } else {
                break;
            }
        }
    }

    /// 二分查找最接近 `timeline_ms` 的已缓存帧，返回 `(frame_ms, distance_ms)`。
    fn find_nearest_key(&self, timeline_ms: u64) -> Option<(u64, u64)> {
        let prev = self
            .frames
            .range(..=timeline_ms)
            .next_back()
            .map(|(&k, _)| (k, timeline_ms - k));
        let next = self
            .frames
            .range(timeline_ms..)
            .next()
            .map(|(&k, _)| (k, k - timeline_ms));
        match (prev, next) {
            (Some(p), Some(n)) => {
                if p.1 <= n.1 {
                    Some(p)
                } else {
                    Some(n)
                }
            }
            (Some(p), None) => Some(p),
            (None, Some(n)) => Some(n),
            (None, None) => None,
        }
    }

    /// 查询最接近 `timeline_ms` 的帧并更新 LRU 热度。
    ///
    /// 返回 `(帧引用, 距离 ms, 是否处于精确容差内)`；若存在任意已缓存帧则永不返回 `None`。
    fn resolve(&self, timeline_ms: u64, exact_tolerance_ms: u64) -> Option<(&T, u64, bool)> {
        self.last_queried_ms.store(timeline_ms, Ordering::Relaxed);
        self.has_queried.store(true, Ordering::Relaxed);
        let (key, dist) = self.find_nearest_key(timeline_ms)?;
        let entry = self.frames.get(&key)?;
        let tick = self.access_clock.fetch_add(1, Ordering::Relaxed) + 1;
        entry.last_used.store(tick, Ordering::Relaxed);
        Some((&entry.value, dist, dist <= exact_tolerance_ms))
    }

    fn nearest_distance_ms(&self, timeline_ms: u64) -> Option<u64> {
        self.find_nearest_key(timeline_ms).map(|(_, dist)| dist)
    }
}

// ─────────────────────────────── UI 侧待上传队列项 ───────────────────────────────

enum PendingUpload {
    VideoFrame { t_ms: u64, image: ColorImage },
    ImageClip { clip_id: String, image: ColorImage },
}

// ─────────────────────────────── VideoPreviewEngine 公开实现 ───────────────────────────────

/// 纯 Rust 独立 60fps 视频预览帧环缓存引擎。
///
/// 由 UI 主线程持有（例如放在 `StudioApp` 中），内部管理：
/// 1. 独立后台线程 `studio-video-preview`（HTTP 拉取 + Base64 解码 + RGBA8 像素解码）；
/// 2. UI 线程 GPU 纹理帧环缓存（`BTreeMap` 视频帧上限 240 帧 + `HashMap` 静图片段高清纹理）。
pub struct VideoPreviewEngine {
    shared: Arc<SharedWorkerState>,
    event_rx: mpsc::Receiver<PreviewEvent>,
    worker: Option<JoinHandle<()>>,

    active_origin: String,
    active_project_id: String,
    active_updated_at: String,
    active_has_clips: bool,
    active_epoch: u64,

    video_frames: FrameRingStore<TextureHandle>,
    image_clips: HashMap<String, TextureHandle>,
    priority_uploads: VecDeque<PendingUpload>,
    normal_uploads: VecDeque<PendingUpload>,

    strip_loading: bool,
    strip_ready: bool,
    total_duration_ms: u64,
    strip_fps: u32,
    last_error: Option<String>,

    last_scrub_at: Option<Instant>,
    last_scrub_target_ms: Option<u64>,
}

impl VideoPreviewEngine {
    /// 启动独立的 `studio-video-preview` 后台解码线程并初始化空缓存引擎。
    pub fn new(credentials: Arc<dyn CredentialProvider>) -> Self {
        let shared = Arc::new(SharedWorkerState::new());
        let (event_tx, event_rx) = mpsc::channel::<PreviewEvent>();

        let worker_shared = shared.clone();
        let worker = thread::Builder::new()
            .name("studio-video-preview".to_owned())
            .spawn(move || preview_worker_loop(worker_shared, credentials, event_tx))
            .ok();

        let initial_epoch = shared.current_epoch();
        Self {
            shared,
            event_rx,
            worker,
            active_origin: String::new(),
            active_project_id: String::new(),
            active_updated_at: String::new(),
            active_has_clips: false,
            active_epoch: initial_epoch,
            video_frames: FrameRingStore::new(MAX_VIDEO_FRAMES),
            image_clips: HashMap::new(),
            priority_uploads: VecDeque::new(),
            normal_uploads: VecDeque::new(),
            strip_loading: false,
            strip_ready: false,
            total_duration_ms: 0,
            strip_fps: 0,
            last_error: None,
            last_scrub_at: None,
            last_scrub_target_ms: None,
        }
    }

    /// 同步当前选中的视频工程版本（幂等，可在每帧 `update()` 中直接调用）。
    ///
    /// 当 `project_id`、`updated_at`、`origin` 变化，或工程从空变为有片段时：
    /// - 立即递增 epoch 并清空旧 GPU `TextureHandle` 释放显存；
    /// - 若 `has_clips == true`，自动向后台线程发起一次 `PrefetchStrip` 预热。
    pub fn sync_project(
        &mut self,
        origin: &str,
        project_id: &str,
        updated_at: &str,
        has_clips: bool,
    ) {
        self.sync_project_with_options(
            origin,
            project_id,
            updated_at,
            has_clips,
            DEFAULT_STRIP_FPS,
            DEFAULT_STRIP_EDGE,
        );
    }

    /// 使用自定义采样帧率与长边分辨率同步工程并触发预热。
    pub fn sync_project_with_options(
        &mut self,
        origin: &str,
        project_id: &str,
        updated_at: &str,
        has_clips: bool,
        fps: u32,
        edge: u32,
    ) {
        let origin_trimmed = origin.trim().trim_end_matches('/');
        let project_trimmed = project_id.trim();
        let updated_trimmed = updated_at.trim();

        let same_target = self.active_origin == origin_trimmed
            && self.active_project_id == project_trimmed
            && self.active_updated_at == updated_trimmed
            && self.active_has_clips == has_clips;
        if same_target {
            return;
        }

        self.reset_cache_and_bump_epoch();
        self.active_origin = origin_trimmed.to_owned();
        self.active_project_id = project_trimmed.to_owned();
        self.active_updated_at = updated_trimmed.to_owned();
        self.active_has_clips = has_clips;

        if !has_clips || origin_trimmed.is_empty() || project_trimmed.is_empty() {
            return;
        }

        self.strip_loading = true;
        self.strip_ready = false;
        self.last_error = None;
        self.shared.dispatch(
            self.active_epoch,
            PreviewCmd::PrefetchStrip {
                origin: self.active_origin.clone(),
                project_id: self.active_project_id.clone(),
                updated_at: self.active_updated_at.clone(),
                fps,
                edge,
            },
        );
    }

    /// 强制重新拉取当前工程的批量预览帧条（例如用户点击手动刷新或配对码刚刚就绪时）。
    #[allow(dead_code)]
    pub fn force_refresh(&mut self) {
        if !self.active_has_clips
            || self.active_origin.is_empty()
            || self.active_project_id.is_empty()
        {
            return;
        }
        self.reset_cache_and_bump_epoch();
        self.strip_loading = true;
        self.strip_ready = false;
        self.last_error = None;
        self.shared.dispatch(
            self.active_epoch,
            PreviewCmd::PrefetchStrip {
                origin: self.active_origin.clone(),
                project_id: self.active_project_id.clone(),
                updated_at: self.active_updated_at.clone(),
                fps: DEFAULT_STRIP_FPS,
                edge: DEFAULT_STRIP_EDGE,
            },
        );
    }

    /// 清空全部 GPU 纹理缓存并取消后台挂起任务（释放显存）。
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.reset_cache_and_bump_epoch();
        self.active_origin.clear();
        self.active_project_id.clear();
        self.active_updated_at.clear();
        self.active_has_clips = false;
    }

    /// 每帧非阻塞轮询后台解码结果并分批上传 GPU 纹理。
    ///
    /// - 每次调用最多向 GPU 上传 [`MAX_UPLOADS_PER_POLL`]（8）张纹理，防止单帧上传尖峰卡顿；
    /// - 若尚有未上传完的队列项，自动调用 `ctx.request_repaint()` 在下一帧继续上传；
    /// - 返回 `true` 表示本帧有新纹理就绪或缓存状态发生变更。
    pub fn poll(&mut self, ctx: &Context) -> bool {
        self.shared.register_repaint_ctx(ctx);
        let mut changed = false;

        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                PreviewEvent::VideoFrame {
                    epoch,
                    t_ms,
                    image,
                    high_priority,
                } => {
                    if epoch != self.active_epoch {
                        continue;
                    }
                    let queue = if high_priority {
                        &mut self.priority_uploads
                    } else {
                        &mut self.normal_uploads
                    };
                    enqueue_video_upload(queue, t_ms, image);
                }
                PreviewEvent::ImageClip {
                    epoch,
                    clip_id,
                    image,
                } => {
                    if epoch != self.active_epoch {
                        continue;
                    }
                    enqueue_image_clip_upload(&mut self.priority_uploads, clip_id, image);
                }
                PreviewEvent::StripCompleted {
                    epoch,
                    total_duration_ms,
                    fps,
                } => {
                    if epoch != self.active_epoch {
                        continue;
                    }
                    self.strip_loading = false;
                    self.strip_ready = true;
                    self.total_duration_ms = total_duration_ms;
                    self.strip_fps = fps;
                    self.last_error = None;
                    changed = true;
                }
                PreviewEvent::StripFailed { epoch, error } => {
                    if epoch != self.active_epoch {
                        continue;
                    }
                    self.strip_loading = false;
                    self.last_error = Some(error);
                    changed = true;
                }
                PreviewEvent::SingleFrameFailed {
                    epoch,
                    at_ms,
                    error,
                } => {
                    if epoch != self.active_epoch {
                        continue;
                    }
                    self.last_error = Some(format!("@{at_ms}ms: {error}"));
                }
            }
        }

        let mut uploaded = 0usize;
        while uploaded < MAX_UPLOADS_PER_POLL {
            let next_item = self
                .priority_uploads
                .pop_front()
                .or_else(|| self.normal_uploads.pop_front());
            let Some(item) = next_item else {
                break;
            };
            match item {
                PendingUpload::VideoFrame { t_ms, image } => {
                    let tex_name = format!("video_preview_f_{}_{}", self.active_epoch, t_ms);
                    let handle = ctx.load_texture(tex_name, image, TextureOptions::LINEAR);
                    self.video_frames.insert(t_ms, handle);
                }
                PendingUpload::ImageClip { clip_id, image } => {
                    if self.image_clips.len() >= MAX_IMAGE_CLIPS
                        && !self.image_clips.contains_key(&clip_id)
                    {
                        if let Some(evict_key) = self.image_clips.keys().next().cloned() {
                            self.image_clips.remove(&evict_key);
                        }
                    }
                    let tex_name = format!("video_preview_img_{}_{}", self.active_epoch, clip_id);
                    let handle = ctx.load_texture(tex_name, image, TextureOptions::LINEAR);
                    self.image_clips.insert(clip_id, handle);
                }
            }
            uploaded += 1;
            changed = true;
        }

        if uploaded > 0 || !self.priority_uploads.is_empty() || !self.normal_uploads.is_empty() {
            ctx.request_repaint();
        }

        changed
    }

    /// 毫秒级无锁查帧：供监视器在 60fps 渲染中即时获取当前帧 GPU 纹理。
    ///
    /// - 若 `is_image == true`，优先返回 `image_clips` 中对应 `clip_id` 的高清静图纹理（支撑 GPU Ken Burns）；
    /// - 否则在 `video_frames` 中执行 $O(\log N)$ 二分查找：优先返回距离 `<= 250ms` 的精确帧，
    ///   若暂未覆盖该时间点则兜底返回全局最近已缓存帧，保证拖动与播放永不闪黑。
    pub fn resolve_clip_texture(
        &self,
        clip_id: &str,
        is_image: bool,
        timeline_ms: u64,
    ) -> Option<TextureHandle> {
        if is_image {
            if let Some(tex) = self.image_clips.get(clip_id) {
                return Some(tex.clone());
            }
        }
        self.video_frames
            .resolve(timeline_ms, EXACT_FRAME_TOLERANCE_MS)
            .map(|(tex, _, _)| tex.clone())
    }

    /// 仅查静图片段高清纹理（不回退视频帧）。
    #[allow(dead_code)]
    pub fn resolve_image_clip(&self, clip_id: &str) -> Option<TextureHandle> {
        self.image_clips.get(clip_id).cloned()
    }

    /// 仅查视频帧环缓存中的最近帧。
    #[allow(dead_code)]
    pub fn resolve_video_frame(&self, timeline_ms: u64) -> Option<TextureHandle> {
        self.video_frames
            .resolve(timeline_ms, EXACT_FRAME_TOLERANCE_MS)
            .map(|(tex, _, _)| tex.clone())
    }

    /// 检查给定时间点是否已有在 `tolerance_ms` 容差内的缓存帧。
    pub fn has_frame_near(&self, timeline_ms: u64, tolerance_ms: u64) -> bool {
        self.video_frames
            .nearest_distance_ms(timeline_ms)
            .is_some_and(|dist| dist <= tolerance_ms)
    }

    /// 拖动时间轴时的按需单帧兜底请求（带命中跳过 + 60ms 节流 + 后台 Latest-Wins 覆盖）。
    ///
    /// 仅当本地缓存未命中（距离最近已缓存帧 `> 120ms`）且距上次请求超过 `60ms` 时，
    /// 才向后台线程投递 `FetchSingleFrame`。
    pub fn request_scrub_frame(&mut self, origin: &str, project_id: &str, at_ms: u64) {
        let origin_trimmed = origin.trim().trim_end_matches('/');
        let project_trimmed = project_id.trim();
        if origin_trimmed.is_empty() || project_trimmed.is_empty() {
            return;
        }

        // 本地帧环在 120ms 容差内已命中：直接复用 GPU 纹理，零网络请求。
        if self.has_frame_near(at_ms, SCRUB_CACHE_HIT_TOLERANCE_MS) {
            return;
        }

        let now = Instant::now();
        if let Some(last_at) = self.last_scrub_at {
            let elapsed = now.saturating_duration_since(last_at);
            if elapsed < Duration::from_millis(SCRUB_MIN_INTERVAL_MS) {
                return;
            }
            if self.last_scrub_target_ms == Some(at_ms)
                && elapsed < Duration::from_millis(SCRUB_SAME_TARGET_COOLDOWN_MS)
            {
                return;
            }
        }

        self.last_scrub_at = Some(now);
        self.last_scrub_target_ms = Some(at_ms);

        self.shared.dispatch(
            self.active_epoch,
            PreviewCmd::FetchSingleFrame {
                origin: origin_trimmed.to_owned(),
                project_id: project_trimmed.to_owned(),
                at_ms,
            },
        );
    }

    /// 返回当前预览缓存统计状态，供监视器状态徽章展示。
    pub fn stats(&self) -> PreviewCacheStats {
        PreviewCacheStats {
            cached_video_frames: self.video_frames.len(),
            cached_image_clips: self.image_clips.len(),
            strip_loading: self.strip_loading,
            strip_ready: self.strip_ready,
            pending_uploads: self.priority_uploads.len() + self.normal_uploads.len(),
            total_duration_ms: self.total_duration_ms,
            strip_fps: self.strip_fps,
        }
    }

    /// 返回最近一次后台拉取或解码错误（若有），供状态栏或调试面板提示。
    #[allow(dead_code)]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 发送关闭信号，让独立后台解码线程优雅退出（非阻塞，不卡关窗）。
    pub fn shutdown(&mut self) {
        self.shared.bump_epoch();
        self.shared.dispatch(0, PreviewCmd::Shutdown);
    }

    fn reset_cache_and_bump_epoch(&mut self) {
        self.active_epoch = self.shared.bump_epoch();
        self.shared.clear_pending_jobs();
        self.video_frames.clear();
        self.image_clips.clear();
        self.priority_uploads.clear();
        self.normal_uploads.clear();
        self.strip_loading = false;
        self.strip_ready = false;
        self.total_duration_ms = 0;
        self.strip_fps = 0;
        self.last_error = None;
        self.last_scrub_at = None;
        self.last_scrub_target_ms = None;
        // 丢弃通道中残留的旧 epoch 事件。
        while self.event_rx.try_recv().is_ok() {}
    }
}

impl Drop for VideoPreviewEngine {
    fn drop(&mut self) {
        self.shutdown();
        // 释放 `JoinHandle` 而不阻塞主线程关窗：空闲线程会在收到 Condvar 通知后立即退出，
        // 处于 HTTP I/O 中的线程在响应返回或发现 `event_tx` 关闭后自动退出。
        let _ = self.worker.take();
    }
}

fn enqueue_video_upload(queue: &mut VecDeque<PendingUpload>, t_ms: u64, image: ColorImage) {
    for existing in queue.iter_mut() {
        if let PendingUpload::VideoFrame {
            t_ms: existing_t,
            image: existing_img,
        } = existing
        {
            if *existing_t == t_ms {
                *existing_img = image;
                return;
            }
        }
    }
    queue.push_back(PendingUpload::VideoFrame { t_ms, image });
}

fn enqueue_image_clip_upload(
    queue: &mut VecDeque<PendingUpload>,
    clip_id: String,
    image: ColorImage,
) {
    for existing in queue.iter_mut() {
        if let PendingUpload::ImageClip {
            clip_id: existing_id,
            image: existing_img,
        } = existing
        {
            if *existing_id == clip_id {
                *existing_img = image;
                return;
            }
        }
    }
    queue.push_back(PendingUpload::ImageClip { clip_id, image });
}

// ─────────────────────────────── 独立后台解码工作线程 ───────────────────────────────

enum NextWork {
    Single(u64, SingleFrameJob),
    Strip(u64, StripJob),
    Exit,
}

fn preview_worker_loop(
    shared: Arc<SharedWorkerState>,
    credentials: Arc<dyn CredentialProvider>,
    event_tx: mpsc::Sender<PreviewEvent>,
) {
    let client = match Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(STRIP_REQUEST_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return,
    };

    loop {
        let next = wait_for_next_work(&shared);
        match next {
            NextWork::Exit => return,
            NextWork::Single(epoch, job) => {
                if shared.is_cancelled(epoch) {
                    continue;
                }
                if !handle_single_frame(&client, &shared, &credentials, &event_tx, epoch, &job) {
                    return;
                }
            }
            NextWork::Strip(epoch, job) => {
                if shared.is_cancelled(epoch) {
                    continue;
                }
                if !handle_strip_prefetch(&client, &shared, &credentials, &event_tx, epoch, &job) {
                    return;
                }
            }
        }
    }
}

fn wait_for_next_work(shared: &SharedWorkerState) -> NextWork {
    let mut guard = match shared.mailbox.lock() {
        Ok(guard) => guard,
        Err(_) => return NextWork::Exit,
    };
    loop {
        if guard.shutdown {
            return NextWork::Exit;
        }
        // 单帧拖动请求优先于批量预热，保证鼠标拖动零延迟响应。
        if let Some((epoch, job)) = guard.pending_single.take() {
            return NextWork::Single(epoch, job);
        }
        if let Some((epoch, job)) = guard.pending_strip.take() {
            return NextWork::Strip(epoch, job);
        }
        guard = match shared.wake.wait(guard) {
            Ok(guard) => guard,
            Err(_) => return NextWork::Exit,
        };
    }
}

/// 返回 `false` 表示 UI 接收端已关闭，工作线程应立即退出。
fn handle_single_frame(
    client: &Client,
    shared: &SharedWorkerState,
    credentials: &Arc<dyn CredentialProvider>,
    event_tx: &mpsc::Sender<PreviewEvent>,
    epoch: u64,
    job: &SingleFrameJob,
) -> bool {
    let decoded = fetch_and_decode_single_frame(client, credentials.as_ref(), job);
    if shared.is_cancelled(epoch) {
        return true;
    }
    let send_ok = match decoded {
        Ok(image) => event_tx
            .send(PreviewEvent::VideoFrame {
                epoch,
                t_ms: job.at_ms,
                image,
                high_priority: true,
            })
            .is_ok(),
        Err(error) => event_tx
            .send(PreviewEvent::SingleFrameFailed {
                epoch,
                at_ms: job.at_ms,
                error,
            })
            .is_ok(),
    };
    if send_ok {
        shared.request_ui_repaint();
    }
    send_ok
}

/// 返回 `false` 表示 UI 接收端已关闭，工作线程应立即退出。
fn handle_strip_prefetch(
    client: &Client,
    shared: &SharedWorkerState,
    credentials: &Arc<dyn CredentialProvider>,
    event_tx: &mpsc::Sender<PreviewEvent>,
    epoch: u64,
    job: &StripJob,
) -> bool {
    let strip = match fetch_preview_strip(client, credentials.as_ref(), job) {
        Ok(strip) => strip,
        Err(error) => {
            if shared.is_cancelled(epoch) {
                return true;
            }
            let send_ok = event_tx
                .send(PreviewEvent::StripFailed { epoch, error })
                .is_ok();
            if send_ok {
                shared.request_ui_repaint();
            }
            return send_ok;
        }
    };

    if shared.is_cancelled(epoch) {
        return true;
    }

    // 1. 优先解码并推送静态图片段底图，让静图片段在首帧即可开启 60fps GPU Ken Burns。
    for clip in &strip.image_clips {
        if shared.is_cancelled(epoch) {
            return true;
        }
        if clip.clip_id.is_empty() || clip.jpeg_base64.is_empty() {
            continue;
        }
        if let Ok(raw_bytes) = decode_image_base64(&clip.jpeg_base64) {
            if let Ok(image) =
                decode_rgba_color_image(&raw_bytes, IMAGE_CLIP_MAX_EDGE, IMAGE_CLIP_MAX_EDGE)
            {
                if event_tx
                    .send(PreviewEvent::ImageClip {
                        epoch,
                        clip_id: clip.clip_id.clone(),
                        image,
                    })
                    .is_err()
                {
                    return false;
                }
                shared.request_ui_repaint();
            }
        }
    }

    // 2. 逐帧流式解码视频帧，不等 180 帧全解完，解出即发回 UI 线程；
    //    并在解码间隙允许同 epoch 的单帧拖动请求抢占插队！
    for (idx, frame) in strip.frames.iter().enumerate() {
        if shared.is_cancelled(epoch) {
            return true;
        }
        if idx % 4 == 0 {
            if let Some(urgent_single) = shared.take_pending_single(epoch) {
                if !handle_single_frame(client, shared, credentials, event_tx, epoch, &urgent_single)
                {
                    return false;
                }
            }
        }
        if frame.jpeg_base64.is_empty() {
            continue;
        }
        if let Ok(raw_bytes) = decode_image_base64(&frame.jpeg_base64) {
            if let Ok(image) =
                decode_rgba_color_image(&raw_bytes, VIDEO_FRAME_MAX_W, VIDEO_FRAME_MAX_H)
            {
                if event_tx
                    .send(PreviewEvent::VideoFrame {
                        epoch,
                        t_ms: frame.t_ms,
                        image,
                        high_priority: false,
                    })
                    .is_err()
                {
                    return false;
                }
                // 前 12 帧每帧立即唤醒 UI，后续每 4 帧唤醒一次，减少无效跨线程唤醒抖动。
                if idx < 12 || idx % 4 == 3 {
                    shared.request_ui_repaint();
                }
            }
        }
    }

    if shared.is_cancelled(epoch) {
        return true;
    }

    let send_ok = event_tx
        .send(PreviewEvent::StripCompleted {
            epoch,
            total_duration_ms: strip.total_duration_ms,
            fps: strip.fps,
        })
        .is_ok();
    if send_ok {
        shared.request_ui_repaint();
    }
    send_ok
}

fn fetch_preview_strip(
    client: &Client,
    credentials: &dyn CredentialProvider,
    job: &StripJob,
) -> Result<PreviewStripResponse, String> {
    let origin = validate_loopback_origin(&job.origin)?;
    let token = credentials
        .pairing_token()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "尚未在内存中配置 Core 配对码。".to_owned())?;

    let url = format!(
        "{origin}/api/v1/video/projects/{}/preview/strip?fps={}&edge={}&maxFrames={}",
        path_segment(&job.project_id),
        job.fps,
        job.edge,
        job.max_frames,
    );
    let request_id = uuid::Uuid::new_v4().to_string();
    let response = client
        .get(url)
        .bearer_auth(token.as_str())
        .header("X-Request-Id", request_id)
        .timeout(STRIP_REQUEST_TIMEOUT)
        .send()
        .map_err(|err| format!("拉取视频预览帧条失败：{err}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!("预览帧条接口返回 HTTP {}", status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_STRIP_RESPONSE_BYTES)
    {
        return Err("预览帧条响应体超过 64 MiB 安全上限。".to_owned());
    }

    let mut body = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(0)
            .min(MAX_STRIP_RESPONSE_BYTES) as usize,
    );
    response
        .take(MAX_STRIP_RESPONSE_BYTES.saturating_add(1))
        .read_to_end(&mut body)
        .map_err(|_| "读取视频预览帧条响应体失败。".to_owned())?;
    if body.is_empty() || body.len() as u64 > MAX_STRIP_RESPONSE_BYTES {
        return Err("视频预览帧条响应为空或超过安全上限。".to_owned());
    }

    parse_strip_envelope(&body)
}

fn fetch_and_decode_single_frame(
    client: &Client,
    credentials: &dyn CredentialProvider,
    job: &SingleFrameJob,
) -> Result<ColorImage, String> {
    let origin = validate_loopback_origin(&job.origin)?;
    let token = credentials
        .pairing_token()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "尚未在内存中配置 Core 配对码。".to_owned())?;

    let url = format!(
        "{origin}/api/v1/video/projects/{}/frame?atMs={}&edge={DEFAULT_SINGLE_FRAME_EDGE}",
        path_segment(&job.project_id),
        job.at_ms,
    );
    let request_id = uuid::Uuid::new_v4().to_string();
    let response = client
        .get(url)
        .bearer_auth(token.as_str())
        .header("X-Request-Id", request_id)
        .timeout(SINGLE_FRAME_TIMEOUT)
        .send()
        .map_err(|err| format!("拉取单帧预览失败：{err}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!("单帧预览接口返回 HTTP {}", status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_SINGLE_FRAME_BYTES)
    {
        return Err("单帧预览响应超过 4 MiB 安全上限。".to_owned());
    }

    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(0)
            .min(MAX_SINGLE_FRAME_BYTES) as usize,
    );
    response
        .take(MAX_SINGLE_FRAME_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| "读取单帧预览数据失败。".to_owned())?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_SINGLE_FRAME_BYTES {
        return Err("单帧预览数据为空或超过 4 MiB 安全上限。".to_owned());
    }

    decode_rgba_color_image(&bytes, VIDEO_FRAME_MAX_W, VIDEO_FRAME_MAX_H)
}

/// 解析 Core 信封 `{ "data": PreviewStripResponse }` 或裸 `PreviewStripResponse` JSON。
pub fn parse_strip_envelope(body: &[u8]) -> Result<PreviewStripResponse, String> {
    let root: serde_json::Value =
        serde_json::from_slice(body).map_err(|err| format!("预览帧条 JSON 解析失败：{err}"))?;
    let payload = root.get("data").cloned().unwrap_or(root);
    serde_json::from_value::<PreviewStripResponse>(payload)
        .map_err(|err| format!("预览帧条数据结构不匹配：{err}"))
}

fn decode_rgba_color_image(bytes: &[u8], max_w: u32, max_h: u32) -> Result<ColorImage, String> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "无法识别预览帧图片格式。".to_owned())?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| "无法读取预览帧尺寸。".to_owned())?;
    if width == 0
        || height == 0
        || width > MAX_DECODE_DIM
        || height > MAX_DECODE_DIM
        || u64::from(width) * u64::from(height) > MAX_DECODE_PIXELS
    {
        return Err("预览帧尺寸超过 800 万像素安全限制。".to_owned());
    }

    let img = image::load_from_memory(bytes)
        .map_err(|_| "预览帧图像解码失败。".to_owned())?;
    let rgba = if img.width() > max_w || img.height() > max_h {
        img.thumbnail(max_w, max_h).to_rgba8()
    } else {
        img.to_rgba8()
    };
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

fn validate_loopback_origin(origin: &str) -> Result<String, String> {
    let trimmed = origin.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "无效的 Core API 地址。".to_owned())?;
    let host = parsed.host_str().unwrap_or_default();
    let host = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let loopback = host
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false);
    if !loopback
        || !matches!(parsed.scheme(), "http" | "https")
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("预览引擎仅允许连接本机数字回环 IP 的 HTTP(S) Core 服务。".to_owned());
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ─────────────────────────────── 零依赖纯 Rust Base64 解码器 ───────────────────────────────

const B64_INVALID: u8 = 0xFF;

const fn build_base64_lut() -> [u8; 256] {
    let mut lut = [B64_INVALID; 256];
    let mut i = 0u8;
    while i < 26 {
        lut[(b'A' + i) as usize] = i;
        lut[(b'a' + i) as usize] = i + 26;
        i += 1;
    }
    let mut d = 0u8;
    while d < 10 {
        lut[(b'0' + d) as usize] = d + 52;
        d += 1;
    }
    lut[b'+' as usize] = 62;
    lut[b'/' as usize] = 63;
    lut
}

const B64_LUT: [u8; 256] = build_base64_lut();

/// 标准 RFC 4648 Base64 纯 Rust 零依赖解码器。
///
/// - 自动忽略 ASCII 空白字符（空格、`\r`、`\n`、`\t`）；
/// - 严格校验 `=` / `==` 补齐位置、4 字符对齐与非法字符。
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() / 4).saturating_mul(3));
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut ended = false;

    for byte in input.bytes() {
        if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
            continue;
        }
        if ended {
            return Err("Base64 填充符 '=' 后出现多余数据。".to_owned());
        }
        quad[qlen] = byte;
        qlen += 1;
        if qlen < 4 {
            continue;
        }
        qlen = 0;

        let v0 = B64_LUT[quad[0] as usize];
        let v1 = B64_LUT[quad[1] as usize];
        if v0 == B64_INVALID || v1 == B64_INVALID {
            return Err("Base64 包含非法字符或无效的起始填充。".to_owned());
        }
        out.push((v0 << 2) | (v1 >> 4));

        if quad[2] == b'=' {
            if quad[3] != b'=' {
                return Err("Base64 填充格式非法。".to_owned());
            }
            ended = true;
        } else {
            let v2 = B64_LUT[quad[2] as usize];
            if v2 == B64_INVALID {
                return Err(format!("Base64 包含非法字符：0x{:02X}", quad[2]));
            }
            out.push((v1 << 4) | (v2 >> 2));
            if quad[3] == b'=' {
                ended = true;
            } else {
                let v3 = B64_LUT[quad[3] as usize];
                if v3 == B64_INVALID {
                    return Err(format!("Base64 包含非法字符：0x{:02X}", quad[3]));
                }
                out.push((v2 << 6) | v3);
            }
        }
    }

    if qlen != 0 {
        return Err("Base64 长度无效（有效字符数必须是 4 的倍数）。".to_owned());
    }
    Ok(out)
}

/// 兼容可选 `data:image/...;base64,` 前缀的图像 Base64 解码辅助函数。
fn decode_image_base64(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    let payload = if let Some(rest) = trimmed.strip_prefix("data:") {
        rest.split_once(";base64,")
            .map(|(_, data)| data)
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    decode_base64(payload)
}

// ─────────────────────────────── 单元测试 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_rfc4648_vectors_and_padding() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("  \r\n\t ").unwrap(), b"");
        assert_eq!(decode_base64("Zg==").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_base64("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_base64("Zm9vYg==").unwrap(), b"foob");
        assert_eq!(decode_base64("Zm9vYmE=").unwrap(), b"fooba");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
    }

    #[test]
    fn base64_ignores_whitespace_and_handles_plus_slash_bytes() {
        let multiline = "  +/+A\r\n  AQID\tBA== \n";
        assert_eq!(
            decode_base64(multiline).unwrap(),
            vec![0xFB, 0xFF, 0x80, 0x01, 0x02, 0x03, 0x04]
        );

        let data_url = "data:image/jpeg;base64,Zm9v\nYmFy";
        assert_eq!(decode_image_base64(data_url).unwrap(), b"foobar");
    }

    #[test]
    fn base64_rejects_invalid_chars_padding_and_length() {
        assert!(decode_base64("Zm9!").is_err());
        assert!(decode_base64("你好==").is_err());
        assert!(decode_base64("Zg=").is_err());
        assert!(decode_base64("Z").is_err());
        assert!(decode_base64("Z===").is_err());
        assert!(decode_base64("====").is_err());
        assert!(decode_base64("Zg=a").is_err());
        assert!(decode_base64("Zg==Zg==").is_err());
    }

    #[test]
    fn frame_ring_binary_search_exact_and_fallback() {
        let mut ring = FrameRingStore::new(MAX_VIDEO_FRAMES);
        assert!(ring.resolve(1000, EXACT_FRAME_TOLERANCE_MS).is_none());

        for t in [0u64, 500, 1000, 2000, 5000] {
            ring.insert(t, format!("frame_{t}"));
        }

        // 精确命中
        let (val, dist, exact) = ring.resolve(1000, EXACT_FRAME_TOLERANCE_MS).unwrap();
        assert_eq!(val, "frame_1000");
        assert_eq!(dist, 0);
        assert!(exact);

        // 容差内偏左（1180 距 1000 为 180ms <= 250ms）
        let (val, dist, exact) = ring.resolve(1180, EXACT_FRAME_TOLERANCE_MS).unwrap();
        assert_eq!(val, "frame_1000");
        assert_eq!(dist, 180);
        assert!(exact);

        // 容差内偏右（1820 距 2000 为 180ms <= 250ms）
        let (val, dist, exact) = ring.resolve(1820, EXACT_FRAME_TOLERANCE_MS).unwrap();
        assert_eq!(val, "frame_2000");
        assert_eq!(dist, 180);
        assert!(exact);

        // 超出 250ms 容差时兜底返回最近帧，不闪黑
        let (val, dist, exact) = ring.resolve(3200, EXACT_FRAME_TOLERANCE_MS).unwrap();
        assert_eq!(val, "frame_2000");
        assert_eq!(dist, 1200);
        assert!(!exact);

        // 超出末尾时兜底返回最后一帧
        let (val, dist, exact) = ring.resolve(9500, EXACT_FRAME_TOLERANCE_MS).unwrap();
        assert_eq!(val, "frame_5000");
        assert_eq!(dist, 4500);
        assert!(!exact);

        // 距离只读检查
        assert_eq!(ring.nearest_distance_ms(2100), Some(100));
    }

    #[test]
    fn frame_ring_enforces_240_cap_with_lru_eviction() {
        let mut ring = FrameRingStore::new(MAX_VIDEO_FRAMES);
        for i in 0..240u64 {
            ring.insert(i * 100, i);
        }
        assert_eq!(ring.len(), 240);

        // 访问最早的 0ms 与 100ms，刷新它们的 LRU 热度
        assert_eq!(ring.resolve(0, EXACT_FRAME_TOLERANCE_MS).unwrap().0, &0);
        assert_eq!(ring.resolve(100, EXACT_FRAME_TOLERANCE_MS).unwrap().0, &1);

        // 再插入 5 帧，触发 5 次 LRU 淘汰：应保住 0ms 和 100ms，淘汰未访问的 200ms..=600ms
        for i in 240..245u64 {
            ring.insert(i * 100, i);
        }
        assert_eq!(ring.len(), 240);
        assert!(ring.frames.contains_key(&0));
        assert!(ring.frames.contains_key(&100));
        for evicted_t in [200u64, 300, 400, 500, 600] {
            assert!(
                !ring.frames.contains_key(&evicted_t),
                "expected LRU frame at {evicted_t}ms to be evicted"
            );
        }
        assert!(ring.frames.contains_key(&24400));

        // 覆盖已有时间戳不增加容量、不误删其他帧
        ring.insert(24400, 999);
        assert_eq!(ring.len(), 240);
        assert_eq!(
            ring.resolve(24400, EXACT_FRAME_TOLERANCE_MS).unwrap().0,
            &999
        );
    }

    #[test]
    fn strip_response_deserializes_envelope_and_raw_json() {
        let enveloped = r#"{
            "ok": true,
            "data": {
                "projectId": "proj-001",
                "updatedAt": "2026-12-02T19:40:00Z",
                "totalDurationMs": 7500,
                "fps": 12,
                "edge": 480,
                "frames": [
                    { "tMs": 0, "clipId": "clip-v1", "jpegBase64": "Zm9v" },
                    { "tMs": 83, "clipId": "clip-v1", "jpegBase64": "YmFy" }
                ],
                "imageClips": [
                    {
                        "clipId": "clip-img1",
                        "mediaId": "media-img1",
                        "startMs": 2000,
                        "durationMs": 3000,
                        "kenBurns": "zoom-in",
                        "jpegBase64": "Zg=="
                    }
                ]
            }
        }"#;

        let parsed = parse_strip_envelope(enveloped.as_bytes()).unwrap();
        assert_eq!(parsed.project_id, "proj-001");
        assert_eq!(parsed.updated_at, "2026-12-02T19:40:00Z");
        assert_eq!(parsed.total_duration_ms, 7500);
        assert_eq!(parsed.fps, 12);
        assert_eq!(parsed.edge, 480);
        assert_eq!(parsed.frames.len(), 2);
        assert_eq!(parsed.frames[1].t_ms, 83);
        assert_eq!(parsed.frames[1].clip_id, "clip-v1");
        assert_eq!(decode_base64(&parsed.frames[0].jpeg_base64).unwrap(), b"foo");
        assert_eq!(parsed.image_clips.len(), 1);
        assert_eq!(parsed.image_clips[0].clip_id, "clip-img1");
        assert_eq!(parsed.image_clips[0].start_ms, 2000);
        assert_eq!(parsed.image_clips[0].duration_ms, 3000);
        assert_eq!(parsed.image_clips[0].ken_burns, "zoom-in");

        // 也支持无 data 信封包裹的裸 JSON 与缺省字段
        let raw = r#"{
            "projectId": "proj-002",
            "updatedAt": "2026-12-02T19:41:00Z",
            "totalDurationMs": 1200,
            "fps": 12,
            "edge": 480,
            "frames": []
        }"#;
        let parsed_raw = parse_strip_envelope(raw.as_bytes()).unwrap();
        assert_eq!(parsed_raw.project_id, "proj-002");
        assert!(parsed_raw.frames.is_empty());
        assert!(parsed_raw.image_clips.is_empty());
    }

    #[test]
    fn loopback_origin_validation_matches_security_baseline() {
        assert_eq!(
            validate_loopback_origin("http://127.0.0.1:47321/").unwrap(),
            "http://127.0.0.1:47321"
        );
        assert_eq!(
            validate_loopback_origin("http://[::1]:47321").unwrap(),
            "http://[::1]:47321"
        );
        assert!(validate_loopback_origin("https://example.com").is_err());
        assert!(validate_loopback_origin("http://127.0.0.1:47321/extra").is_err());
        assert!(validate_loopback_origin("http://user:pass@127.0.0.1:47321").is_err());
    }

    #[test]
    fn worker_mailbox_latest_wins_and_epoch_cancellation() {
        let shared = SharedWorkerState::new();
        let epoch = shared.current_epoch();

        // 连续投递多次单帧请求，仅保留最后一次（Latest-Wins，不积压）
        for at_ms in [100u64, 250, 800, 1450] {
            shared.dispatch(
                epoch,
                PreviewCmd::FetchSingleFrame {
                    origin: "http://127.0.0.1:47321".to_owned(),
                    project_id: "proj-1".to_owned(),
                    at_ms,
                },
            );
        }
        let latest = shared.take_pending_single(epoch).expect("latest single frame");
        assert_eq!(latest.at_ms, 1450);
        assert!(shared.take_pending_single(epoch).is_none());

        // 推进 epoch 后旧任务立即被标记取消
        assert!(!shared.is_cancelled(epoch));
        let next_epoch = shared.bump_epoch();
        assert!(shared.is_cancelled(epoch));
        assert!(!shared.is_cancelled(next_epoch));
    }
}
