//! 工位 ②：透明循环视频舞台工坊 (`AlphaVideoStage`) 核心协议、FFmpeg 双通道打包与舞台推送。
//!
//! 产线职责：
//! 1. **首尾帧锁死 (`first_frame == last_frame`) I2V 任务构造**：确保云端图生视频首尾无缝闭环；
//! 2. **双通道 Packed H.264/MP4 编码 (`CREATE_NO_WINDOW`)**：
//!    将透明 PNG 序列或去背视频打包为 `[左 RGB (W×H)] + [8px 纯黑 Guard Band] + [右全分辨率 Alpha (W×H)]`
//!    的标准 `.avloop` 目录（含 `loop.mp4`、`poster.png`、`stage_loop.json`）；
//! 3. **一键推送 AgentSoul 舞台目录**：动态发现目标舞台目录（零硬编码本机用户名），原子同步 `.avloop` 资产。

use chrono::Utc;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use thiserror::Error;

use studio_api::{ApiError, VideoGenerateRequest, VideoProtocol};

use crate::microrig::{
    BACKDROP_OBSIDIAN_DARK_RGB, build_microrig_from_rgba, decontaminate_alpha_fringe,
    MicroRigBuildOptions,
};
use crate::video_hw::{apply_no_window, h264_encode_args, probe_hardware_encoders};

/// 左右 RGB 与 Alpha 半场之间的防色度串扰隔离带宽度（8 像素纯黑）。
pub const AVLOOP_GUARD_BAND_PX: u32 = 8;
/// `.avloop` 清单协议标识。
pub const AVLOOP_SCHEMA: &str = "agentsoul.avloop.v1";

#[derive(Debug, Error)]
pub enum AvLoopError {
    #[error("请求参数不合法: {0}")]
    InvalidInput(String),
    #[error("读取或解码图像帧失败: {0}")]
    DecodeImage(String),
    #[error("编码 PNG 失败: {0}")]
    EncodePng(String),
    #[error("未找到可用的 FFmpeg 可执行程序 ({program}): {reason}")]
    FfmpegUnavailable { program: String, reason: String },
    #[error("FFmpeg 双通道编码失败: {0}")]
    FfmpegFailed(String),
    #[error("文件系统读写失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("序列化 stage_loop.json 失败: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopManifest {
    pub schema: String,
    pub name: String,
    pub created_at: String,
    pub video_file: String,
    pub poster_file: String,
    pub logical_width: u32,
    pub logical_height: u32,
    pub guard_band_px: u32,
    pub packed_width: u32,
    pub packed_height: u32,
    pub fps: u32,
    pub frame_count: u32,
    pub duration_ms: u64,
    pub loop_playback: bool,
    pub first_last_frame_locked: bool,
    pub encoder: String,
    pub rgb_region: AvLoopRect,
    pub guard_region: AvLoopRect,
    pub alpha_region: AvLoopRect,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopPackReceipt {
    pub bundle_dir: String,
    pub manifest_file: String,
    pub video_file: String,
    pub poster_file: String,
    pub video_bytes: u64,
    pub manifest: AvLoopManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AvLoopStagePushReceipt {
    pub source_bundle_dir: String,
    pub target_stage_root: String,
    pub target_bundle_dir: String,
    pub active_pointer_file: String,
    pub copied_files: Vec<String>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedLoopI2vParams {
    pub profile_id: String,
    #[serde(default)]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub negative_prompt: Option<String>,
    /// 用于同时锁定首帧与尾帧的图库作品 `jobId`。
    pub frame_job_id: String,
    /// 用于同时锁定首帧与尾帧的图库作品 `assetId`。
    pub frame_asset_id: String,
    #[serde(default)]
    pub duration_seconds: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
    #[serde(default)]
    pub aspect_ratio: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub protocol: Option<VideoProtocol>,
}

/// 构造严格首尾帧锁死 (`first_frame = last_frame`) 的循环图生视频请求。
pub fn build_locked_loop_video_request(
    params: LockedLoopI2vParams,
) -> Result<VideoGenerateRequest, ApiError> {
    let job_id = params.frame_job_id.trim();
    let asset_id = params.frame_asset_id.trim();
    if job_id.is_empty() || asset_id.is_empty() {
        return Err(ApiError::invalid(
            "透明循环视频舞台要求提供非空的锚点帧 frameJobId 与 frameAssetId，以锁死首尾帧一致",
        ));
    }
    let prompt_trimmed = params.prompt.trim();
    let final_prompt = if prompt_trimmed.is_empty() {
        default_seamless_loop_prompt().to_owned()
    } else {
        prompt_trimmed.to_owned()
    };

    let req = VideoGenerateRequest {
        profile_id: params.profile_id.trim().to_owned(),
        model: params.model.and_then(|m| {
            let t = m.trim().to_owned();
            (!t.is_empty()).then_some(t)
        }),
        prompt: final_prompt,
        negative_prompt: params.negative_prompt.or_else(|| {
            Some("camera cut, zoom, pan, morphing face, deformed hands, flickering background".to_owned())
        }),
        duration_seconds: Some(params.duration_seconds.unwrap_or(5).clamp(2, 15)),
        aspect_ratio: params.aspect_ratio,
        resolution: params.resolution,
        fps: Some(params.fps.unwrap_or(24).clamp(12, 60)),
        first_frame_job_id: Some(job_id.to_owned()),
        first_frame_asset_id: Some(asset_id.to_owned()),
        last_frame_job_id: Some(job_id.to_owned()),
        last_frame_asset_id: Some(asset_id.to_owned()),
        generate_audio: Some(false),
        seed: params.seed,
        protocol: params.protocol,
        extra_body: None,
        attach_to_project_id: None,
    };
    req.validate()?;
    Ok(req)
}

/// 默认二游待机微动无缝循环提示词。
pub fn default_seamless_loop_prompt() -> &'static str {
    "2D live illustration idle loop, locked static camera, gentle natural breathing, subtle hair and ribbon sway in soft breeze, natural eye blink once and return to exact starting pose, preserve original lineart and face details, seamless loop"
}

/// 计算给定逻辑宽高对齐偶数后的 `.avloop` 双通道几何布局（左 RGB + 8px Guard Band + 右 Alpha）。
pub fn compute_packed_geometry(raw_width: u32, raw_height: u32) -> (u32, u32, u32, AvLoopRect, AvLoopRect, AvLoopRect) {
    let w = (raw_width.max(2) / 2) * 2;
    let h = (raw_height.max(2) / 2) * 2;
    let guard = AVLOOP_GUARD_BAND_PX;
    let packed_w = w * 2 + guard;
    let rgb_rect = AvLoopRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    let guard_rect = AvLoopRect {
        x: w,
        y: 0,
        width: guard,
        height: h,
    };
    let alpha_rect = AvLoopRect {
        x: w + guard,
        y: 0,
        width: w,
        height: h,
    };
    (w, h, packed_w, rgb_rect, guard_rect, alpha_rect)
}

/// 将单帧透明 `RgbaImage` 编码为 `(2*W + 8) x H` 的 `rgb24` 字节缓冲区：
/// 左半场为深黑安全底合成/反混合后的干净 RGB，中段 8px 为纯黑隔离带，右半场为全分辨率 Alpha 灰度。
pub fn pack_single_rgba_frame_rgb24(frame: &RgbaImage, logical_w: u32, logical_h: u32) -> Vec<u8> {
    let packed_w = logical_w * 2 + AVLOOP_GUARD_BAND_PX;
    let mut buf = vec![0u8; (packed_w as usize) * (logical_h as usize) * 3];
    let stride = (packed_w as usize) * 3;
    let alpha_x_offset = (logical_w + AVLOOP_GUARD_BAND_PX) as usize;
    let src_w = frame.width();
    let src_h = frame.height();

    for y in 0..logical_h {
        let sy = y.min(src_h.saturating_sub(1));
        let row_start = (y as usize) * stride;
        for x in 0..logical_w {
            let sx = x.min(src_w.saturating_sub(1));
            let p = *frame.get_pixel(sx, sy);
            let a = p[3];
            // 左侧 RGB：对 a > 0 直接保留反混合后的干净前景 RGB（避免二次乘 alpha 发暗），
            // 对 a == 0 填纯黑 [0,0,0]，配合右侧全分辨率 Alpha 在舞台 Shader 中直乘还原无损边缘。
            let (r, g, b) = if a == 0 {
                (0u8, 0u8, 0u8)
            } else {
                (p[0], p[1], p[2])
            };
            let left_idx = row_start + (x as usize) * 3;
            buf[left_idx] = r;
            buf[left_idx + 1] = g;
            buf[left_idx + 2] = b;

            // 中段 [logical_w .. logical_w + 8) 默认已是 [0, 0, 0] 纯黑 Guard Band

            // 右侧全分辨率 Alpha 灰度 [a, a, a]
            let right_idx = row_start + (alpha_x_offset + (x as usize)) * 3;
            buf[right_idx] = a;
            buf[right_idx + 1] = a;
            buf[right_idx + 2] = a;
        }
    }
    buf
}

/// 将内存中的透明 RGBA 帧序列通过本机 `ffmpeg`（`CREATE_NO_WINDOW`）打包为标准 `.avloop` 目录。
pub fn pack_rgba_frames_to_avloop(
    ffmpeg_program: &Path,
    frames: &[RgbaImage],
    fps: u32,
    parent_output_dir: &Path,
    slug: &str,
) -> Result<AvLoopPackReceipt, AvLoopError> {
    if frames.is_empty() {
        return Err(AvLoopError::InvalidInput("至少需要 1 帧透明 RGBA 图像才能打包 .avloop".into()));
    }
    let fps = fps.clamp(8, 60);
    let first_clean = decontaminate_alpha_fringe(&frames[0], [255, 255, 255]);
    let (logical_w, logical_h, packed_w, rgb_region, guard_region, alpha_region) =
        compute_packed_geometry(first_clean.width(), first_clean.height());

    let safe_slug = sanitize_slug(slug);
    let bundle_dir = parent_output_dir.join(format!("{safe_slug}.avloop"));
    std::fs::create_dir_all(&bundle_dir)?;

    let poster_path = bundle_dir.join("poster.png");
    let video_path = bundle_dir.join("loop.mp4");
    let manifest_path = bundle_dir.join("stage_loop.json");

    // 写出首帧纯净透明 poster.png（裁剪对齐到 logical_w x logical_h）
    let poster_aligned = align_rgba_even(&first_clean, logical_w, logical_h);
    write_png_file(&poster_aligned, &poster_path)?;

    let hw = probe_hardware_encoders(ffmpeg_program);
    let encode_result = run_rawvideo_ffmpeg_encode(
        ffmpeg_program,
        &hw.active_encoder,
        frames,
        logical_w,
        logical_h,
        packed_w,
        fps,
        &video_path,
    );

    // 若硬件编码器因特殊分辨率限制报错，自动无缝回退到 libx264 软编确保产线 100% 稳健
    let used_encoder = match encode_result {
        Ok(()) => hw.active_encoder,
        Err(_) if hw.active_encoder != "libx264" => {
            run_rawvideo_ffmpeg_encode(
                ffmpeg_program,
                "libx264",
                frames,
                logical_w,
                logical_h,
                packed_w,
                fps,
                &video_path,
            )?;
            "libx264".to_owned()
        }
        Err(err) => return Err(err),
    };

    let frame_count = frames.len() as u32;
    let duration_ms = ((u64::from(frame_count) * 1000) / u64::from(fps)).max(40);
    let manifest = AvLoopManifest {
        schema: AVLOOP_SCHEMA.to_owned(),
        name: safe_slug,
        created_at: Utc::now().to_rfc3339(),
        video_file: "loop.mp4".to_owned(),
        poster_file: "poster.png".to_owned(),
        logical_width: logical_w,
        logical_height: logical_h,
        guard_band_px: AVLOOP_GUARD_BAND_PX,
        packed_width: packed_w,
        packed_height: logical_h,
        fps,
        frame_count,
        duration_ms,
        loop_playback: true,
        first_last_frame_locked: true,
        encoder: used_encoder,
        rgb_region,
        guard_region,
        alpha_region,
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    std::fs::write(&manifest_path, &manifest_bytes)?;
    let video_bytes = std::fs::metadata(&video_path)?.len();

    Ok(AvLoopPackReceipt {
        bundle_dir: crate::strip_verbatim_prefix(&bundle_dir.to_string_lossy()),
        manifest_file: crate::strip_verbatim_prefix(&manifest_path.to_string_lossy()),
        video_file: crate::strip_verbatim_prefix(&video_path.to_string_lossy()),
        poster_file: crate::strip_verbatim_prefix(&poster_path.to_string_lossy()),
        video_bytes,
        manifest,
    })
}

/// 从磁盘上的透明 PNG 序列目录打包 `.avloop`。
pub fn pack_png_sequence_dir_to_avloop(
    ffmpeg_program: &Path,
    sequence_dir: &Path,
    fps: u32,
    parent_output_dir: &Path,
    slug: &str,
) -> Result<AvLoopPackReceipt, AvLoopError> {
    if !sequence_dir.is_dir() {
        return Err(AvLoopError::InvalidInput(format!(
            "PNG 序列目录不存在: {}",
            sequence_dir.display()
        )));
    }
    let mut png_paths: Vec<PathBuf> = std::fs::read_dir(sequence_dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        })
        .collect();
    png_paths.sort();

    if png_paths.is_empty() {
        return Err(AvLoopError::InvalidInput(format!(
            "目录中未找到任何 .png 序列帧: {}",
            sequence_dir.display()
        )));
    }

    let mut frames = Vec::with_capacity(png_paths.len());
    for path in &png_paths {
        let bytes = std::fs::read(path)?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| AvLoopError::DecodeImage(format!("{}: {e}", path.display())))?
            .to_rgba8();
        frames.push(img);
    }

    pack_rgba_frames_to_avloop(ffmpeg_program, &frames, fps, parent_output_dir, slug)
}

/// 从单张角色立绘直接合成一段丝滑呼吸微动无缝循环帧（`first_frame == last_frame` 精确闭环）并打包为 `.avloop`！
/// 让用户即使没有云端视频额度，也能本机离线一键生成可直接推送到 AgentSoul 的透明循环舞台包。
pub fn pack_portrait_breathing_loop_to_avloop(
    ffmpeg_program: &Path,
    portrait_bytes: &[u8],
    duration_seconds: u32,
    fps: u32,
    parent_output_dir: &Path,
    slug: &str,
) -> Result<AvLoopPackReceipt, AvLoopError> {
    let src = image::load_from_memory(portrait_bytes)
        .map_err(|e| AvLoopError::DecodeImage(e.to_string()))?
        .to_rgba8();
    let microrig = build_microrig_from_rgba(slug, &src, MicroRigBuildOptions::default())
        .map_err(|e| AvLoopError::DecodeImage(e.to_string()))?;
    let clean = microrig.master_clean;
    let (w, h) = clean.dimensions();

    let fps = fps.clamp(12, 30);
    let secs = duration_seconds.clamp(2, 8);
    let total_frames = (fps * secs).max(24);
    let mut frames = Vec::with_capacity(total_frames as usize);

    // 精确周期正弦呼吸形变：t=0 与 t=N-1 相位平滑衔接，第 0 帧与末尾回到完全静止原画姿态
    for idx in 0..total_frames {
        let phase = (2.0 * std::f32::consts::PI * (idx as f32)) / (total_frames as f32);
        // 使用 (1 - cos(phase)) * 0.5 使 idx=0 时位移严格为 0，整周期一阶导数连续零跳变！
        let breath = 0.5 * (1.0 - phase.cos());
        let sway = phase.sin();
        if idx == 0 {
            frames.push(clean.clone());
            continue;
        }
        let mut frame = RgbaImage::new(w, h);
        let dy_max = (h as f32 * 0.006).clamp(1.0, 5.0);
        let dx_max = (w as f32 * 0.004).clamp(0.8, 3.5);
        for y in 0..h {
            let ny = y as f32 / (h as f32);
            // 上半身轻微呼吸起伏，底部脚踝锚定不动
            let vertical_weight = (1.0 - ny).clamp(0.0, 1.0).powi(2);
            let sy = (y as f32 + breath * dy_max * vertical_weight).clamp(0.0, (h - 1) as f32);
            let sway_weight = ((ny - 0.15).abs()).clamp(0.0, 0.6);
            for x in 0..w {
                let sx = (x as f32 - sway * dx_max * sway_weight).clamp(0.0, (w - 1) as f32);
                let px = bilinear_sample_rgba(&clean, sx, sy);
                if px[3] > 0 {
                    frame.put_pixel(x, y, px);
                }
            }
        }
        frames.push(frame);
    }

    pack_rgba_frames_to_avloop(ffmpeg_program, &frames, fps, parent_output_dir, slug)
}

/// 将外部视频文件（`.mp4` / `.webm` / `.mov`，支持原带透明通道或自动四角采样背景色抠像）
/// 通过本机 `ffmpeg`（`CREATE_NO_WINDOW`）转码打包为标准双通道 `.avloop`。
pub fn pack_video_file_to_avloop(
    ffmpeg_program: &Path,
    input_video: &Path,
    key_color_hex: Option<&str>,
    fps: Option<u32>,
    parent_output_dir: &Path,
    slug: &str,
) -> Result<AvLoopPackReceipt, AvLoopError> {
    if !input_video.is_file() {
        return Err(AvLoopError::InvalidInput(format!(
            "输入视频文件不存在: {}",
            input_video.display()
        )));
    }
    let safe_slug = sanitize_slug(slug);
    let bundle_dir = parent_output_dir.join(format!("{safe_slug}.avloop"));
    std::fs::create_dir_all(&bundle_dir)?;

    let raw_first_path = bundle_dir.join("_probe_first.png");
    let poster_path = bundle_dir.join("poster.png");
    let video_path = bundle_dir.join("loop.mp4");
    let manifest_path = bundle_dir.join("stage_loop.json");

    // 1. 提取首帧用于探测分辨率与四角背景色
    let mut extract_cmd = Command::new(ffmpeg_program);
    apply_no_window(&mut extract_cmd);
    extract_cmd
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input_video)
        .args(["-frames:v", "1"])
        .arg(&raw_first_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let extract_out = extract_cmd.output().map_err(|e| AvLoopError::FfmpegUnavailable {
        program: ffmpeg_program.display().to_string(),
        reason: e.to_string(),
    })?;
    if !extract_out.status.success() || !raw_first_path.is_file() {
        let stderr = String::from_utf8_lossy(&extract_out.stderr);
        return Err(AvLoopError::FfmpegFailed(format!(
            "提取视频首帧失败: {}",
            stderr.trim()
        )));
    }

    let first_bytes = std::fs::read(&raw_first_path)?;
    let _ = std::fs::remove_file(&raw_first_path);
    let first_rgba = image::load_from_memory(&first_bytes)
        .map_err(|e| AvLoopError::DecodeImage(e.to_string()))?
        .to_rgba8();

    let (logical_w, logical_h, packed_w, rgb_region, guard_region, alpha_region) =
        compute_packed_geometry(first_rgba.width(), first_rgba.height());

    // 判断首帧是否自带透明通道，若全不透明则确定抠像背景色
    let has_native_alpha = first_rgba.pixels().any(|p| p[3] < 245);
    let resolved_key_hex = if let Some(explicit) = key_color_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit.trim_start_matches('#').trim_start_matches("0x").to_uppercase())
    } else if !has_native_alpha {
        let corner = first_rgba.get_pixel(0, 0);
        Some(format!("{:02X}{:02X}{:02X}", corner[0], corner[1], corner[2]))
    } else {
        None
    };

    // 生成干净去污染的透明首帧 poster.png
    let poster_clean = match build_microrig_from_rgba(&safe_slug, &first_rgba, MicroRigBuildOptions::default()) {
        Ok(m) => align_rgba_even(&m.master_clean, logical_w, logical_h),
        Err(_) => align_rgba_even(&first_rgba, logical_w, logical_h),
    };
    write_png_file(&poster_clean, &poster_path)?;

    let target_fps = fps.unwrap_or(24).clamp(8, 60);
    let alpha_offset_x = logical_w + AVLOOP_GUARD_BAND_PX;
    let key_stage = match resolved_key_hex.as_deref() {
        Some(hex6) if hex6.len() == 6 && hex6.chars().all(|c| c.is_ascii_hexdigit()) => {
            format!(",colorkey=0x{hex6}:0.14:0.08")
        }
        _ => String::new(),
    };
    let filter_graph = format!(
        "[0:v]fps={target_fps},scale={logical_w}:{logical_h},format=rgba{key_stage},split=2[fg][al];\
         [fg]format=rgb24,pad={packed_w}:{logical_h}:0:0:black[left];\
         [al]alphaextract,format=rgb24[right];\
         [left][right]overlay={alpha_offset_x}:0"
    );

    let hw = probe_hardware_encoders(ffmpeg_program);
    let used_encoder = match run_filter_ffmpeg_encode(
        ffmpeg_program,
        &hw.active_encoder,
        input_video,
        &filter_graph,
        &video_path,
    ) {
        Ok(()) => hw.active_encoder,
        Err(_) if hw.active_encoder != "libx264" => {
            run_filter_ffmpeg_encode(
                ffmpeg_program,
                "libx264",
                input_video,
                &filter_graph,
                &video_path,
            )?;
            "libx264".to_owned()
        }
        Err(e) => return Err(e),
    };

    let _ = BACKDROP_OBSIDIAN_DARK_RGB;
    let manifest = AvLoopManifest {
        schema: AVLOOP_SCHEMA.to_owned(),
        name: safe_slug,
        created_at: Utc::now().to_rfc3339(),
        video_file: "loop.mp4".to_owned(),
        poster_file: "poster.png".to_owned(),
        logical_width: logical_w,
        logical_height: logical_h,
        guard_band_px: AVLOOP_GUARD_BAND_PX,
        packed_width: packed_w,
        packed_height: logical_h,
        fps: target_fps,
        frame_count: target_fps * 5,
        duration_ms: 5000,
        loop_playback: true,
        first_last_frame_locked: true,
        encoder: used_encoder,
        rgb_region,
        guard_region,
        alpha_region,
    };

    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    let video_bytes = std::fs::metadata(&video_path)?.len();

    Ok(AvLoopPackReceipt {
        bundle_dir: crate::strip_verbatim_prefix(&bundle_dir.to_string_lossy()),
        manifest_file: crate::strip_verbatim_prefix(&manifest_path.to_string_lossy()),
        video_file: crate::strip_verbatim_prefix(&video_path.to_string_lossy()),
        poster_file: crate::strip_verbatim_prefix(&poster_path.to_string_lossy()),
        video_bytes,
        manifest,
    })
}

/// 动态解析 AgentSoul 透明循环视频舞台目录（零硬编码用户名或私人绝对路径）。
pub fn resolve_agentsoul_stage_dir(
    explicit_target: Option<&Path>,
    studio_data_dir: &Path,
) -> PathBuf {
    if let Some(explicit) = explicit_target {
        if !explicit.as_os_str().is_empty() {
            return explicit.to_path_buf();
        }
    }
    if let Some(stage_env) = std::env::var_os("AGENT_SOUL_STAGE_DIR") {
        let s = stage_env.to_string_lossy();
        if !s.trim().is_empty() {
            return PathBuf::from(s.trim());
        }
    }
    if let Some(data_env) = std::env::var_os("AGENT_SOUL_DATA") {
        let s = data_env.to_string_lossy();
        if !s.trim().is_empty() {
            return PathBuf::from(s.trim()).join("avatars").join("avloop");
        }
    }
    if let Some(root_env) = std::env::var_os("AGENT_SOUL_ROOT") {
        let s = root_env.to_string_lossy();
        if !s.trim().is_empty() {
            return PathBuf::from(s.trim())
                .join("data")
                .join("avatars")
                .join("avloop");
        }
    }

    // 沿 studio_data_dir 与当前工作目录向上查找相邻的 `agent-soul/data` 仓库目录
    let mut probe_ancestors: Vec<PathBuf> = Vec::new();
    for ancestor in studio_data_dir.ancestors().take(5) {
        probe_ancestors.push(ancestor.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(5) {
            probe_ancestors.push(ancestor.to_path_buf());
        }
    }
    for base in probe_ancestors {
        let candidate = base.join("agent-soul").join("data");
        if candidate.is_dir() {
            return candidate.join("avatars").join("avloop");
        }
    }

    studio_data_dir.join("stage-exports").join("agentsoul-avloop")
}

/// 将已打包的 `.avloop` 目录一键推送到 AgentSoul 舞台目录，并写入 `active_stage_loop.json` 指针。
pub fn push_avloop_to_agentsoul_stage(
    avloop_bundle_dir: &Path,
    explicit_stage_dir: Option<&Path>,
    studio_data_dir: &Path,
) -> Result<AvLoopStagePushReceipt, AvLoopError> {
    if !avloop_bundle_dir.is_dir() {
        return Err(AvLoopError::InvalidInput(format!(
            "待推送的 .avloop 目录不存在: {}",
            avloop_bundle_dir.display()
        )));
    }
    let src_manifest = avloop_bundle_dir.join("stage_loop.json");
    let src_video = avloop_bundle_dir.join("loop.mp4");
    if !src_manifest.is_file() || !src_video.is_file() {
        return Err(AvLoopError::InvalidInput(format!(
            ".avloop 目录缺少 stage_loop.json 或 loop.mp4: {}",
            avloop_bundle_dir.display()
        )));
    }

    let stage_root = resolve_agentsoul_stage_dir(explicit_stage_dir, studio_data_dir);
    let folder_name = avloop_bundle_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("default_stage.avloop");
    let target_bundle_dir = stage_root.join(folder_name);
    std::fs::create_dir_all(&target_bundle_dir)?;

    let mut copied_files = Vec::new();
    let mut total_bytes = 0u64;
    for file_name in ["stage_loop.json", "loop.mp4", "poster.png"] {
        let src = avloop_bundle_dir.join(file_name);
        if src.is_file() {
            let dst = target_bundle_dir.join(file_name);
            let bytes = std::fs::copy(&src, &dst)?;
            total_bytes += bytes;
            copied_files.push(file_name.to_owned());
        }
    }

    let active_pointer_path = stage_root.join("active_stage_loop.json");
    let pointer_payload = serde_json::json!({
        "schema": AVLOOP_SCHEMA,
        "updatedAt": Utc::now().to_rfc3339(),
        "activeBundle": folder_name,
        "manifestPath": format!("{folder_name}/stage_loop.json"),
        "videoPath": format!("{folder_name}/loop.mp4"),
        "posterPath": format!("{folder_name}/poster.png"),
    });
    std::fs::write(&active_pointer_path, serde_json::to_vec_pretty(&pointer_payload)?)?;

    Ok(AvLoopStagePushReceipt {
        source_bundle_dir: crate::strip_verbatim_prefix(&avloop_bundle_dir.to_string_lossy()),
        target_stage_root: crate::strip_verbatim_prefix(&stage_root.to_string_lossy()),
        target_bundle_dir: crate::strip_verbatim_prefix(&target_bundle_dir.to_string_lossy()),
        active_pointer_file: crate::strip_verbatim_prefix(&active_pointer_path.to_string_lossy()),
        copied_files,
        total_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_rawvideo_ffmpeg_encode(
    ffmpeg_program: &Path,
    encoder: &str,
    frames: &[RgbaImage],
    logical_w: u32,
    logical_h: u32,
    packed_w: u32,
    fps: u32,
    output_mp4: &Path,
) -> Result<(), AvLoopError> {
    let mut cmd = Command::new(ffmpeg_program);
    apply_no_window(&mut cmd);
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        &format!("{packed_w}x{logical_h}"),
        "-r",
        &fps.to_string(),
        "-i",
        "pipe:0",
        "-an",
    ]);
    for arg in h264_encode_args(encoder) {
        cmd.arg(arg);
    }
    cmd.args(["-movflags", "+faststart"]);
    cmd.arg(output_mp4);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| AvLoopError::FfmpegUnavailable {
        program: ffmpeg_program.display().to_string(),
        reason: e.to_string(),
    })?;

    let mut write_err = None;
    if let Some(mut stdin) = child.stdin.take() {
        for frame in frames {
            let clean = decontaminate_alpha_fringe(frame, [255, 255, 255]);
            let packed_rgb = pack_single_rgba_frame_rgb24(&clean, logical_w, logical_h);
            if let Err(e) = stdin.write_all(&packed_rgb) {
                write_err = Some(e);
                break;
            }
        }
        let _ = stdin.flush();
    }

    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(AvLoopError::FfmpegFailed(stderr.trim().to_owned()));
    }
    if let Some(e) = write_err {
        return Err(AvLoopError::Io(e));
    }
    Ok(())
}

fn run_filter_ffmpeg_encode(
    ffmpeg_program: &Path,
    encoder: &str,
    input_video: &Path,
    filter_graph: &str,
    output_mp4: &Path,
) -> Result<(), AvLoopError> {
    let mut cmd = Command::new(ffmpeg_program);
    apply_no_window(&mut cmd);
    let mut args: Vec<OsString> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-i".into(),
        input_video.as_os_str().to_owned(),
        "-vf".into(),
        filter_graph.into(),
        "-an".into(),
    ];
    args.extend(h264_encode_args(encoder));
    args.push("-movflags".into());
    args.push("+faststart".into());
    args.push(output_mp4.as_os_str().to_owned());

    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let out = cmd.output().map_err(|e| AvLoopError::FfmpegUnavailable {
        program: ffmpeg_program.display().to_string(),
        reason: e.to_string(),
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(AvLoopError::FfmpegFailed(stderr.trim().to_owned()));
    }
    Ok(())
}

fn align_rgba_even(src: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    if src.dimensions() == (w, h) {
        return src.clone();
    }
    let mut out = RgbaImage::new(w, h);
    for y in 0..h {
        let sy = y.min(src.height().saturating_sub(1));
        for x in 0..w {
            let sx = x.min(src.width().saturating_sub(1));
            out.put_pixel(x, y, *src.get_pixel(sx, sy));
        }
    }
    out
}

fn bilinear_sample_rgba(img: &RgbaImage, fx: f32, fy: f32) -> Rgba<u8> {
    let (w, h) = img.dimensions();
    let x0 = fx.floor().clamp(0.0, (w - 1) as f32) as u32;
    let y0 = fy.floor().clamp(0.0, (h - 1) as f32) as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);

    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;

    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = f32::from(p00[c]) * (1.0 - tx) + f32::from(p10[c]) * tx;
        let bot = f32::from(p01[c]) * (1.0 - tx) + f32::from(p11[c]) * tx;
        out[c] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
    }
    Rgba(out)
}

fn write_png_file(img: &RgbaImage, path: &Path) -> Result<(), AvLoopError> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .map_err(|e| AvLoopError::EncodePng(e.to_string()))?;
    std::fs::write(path, buf)?;
    Ok(())
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('_');
        }
    }
    if out.is_empty() {
        "stage_loop".to_owned()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn locked_loop_i2v_request_enforces_first_equals_last_frame() {
        let req = build_locked_loop_video_request(LockedLoopI2vParams {
            profile_id: "video-cloud".into(),
            model: Some("kling-v2".into()),
            prompt: String::new(),
            negative_prompt: None,
            frame_job_id: "job-anchor-01".into(),
            frame_asset_id: "asset-anchor-01".into(),
            duration_seconds: Some(5),
            fps: Some(24),
            aspect_ratio: Some("9:16".into()),
            resolution: Some("1080p".into()),
            seed: Some(42),
            protocol: None,
        })
        .expect("锁死首尾帧 I2V 请求应构造成功");

        assert_eq!(req.first_frame_job_id.as_deref(), Some("job-anchor-01"));
        assert_eq!(req.last_frame_job_id.as_deref(), Some("job-anchor-01"));
        assert_eq!(req.first_frame_asset_id.as_deref(), Some("asset-anchor-01"));
        assert_eq!(req.last_frame_asset_id.as_deref(), Some("asset-anchor-01"));
        assert_eq!(req.first_frame_job_id, req.last_frame_job_id);
        assert_eq!(req.first_frame_asset_id, req.last_frame_asset_id);
        assert_eq!(req.generate_audio, Some(false));
    }

    #[test]
    fn packed_geometry_and_frame_buffer_preserve_8px_guard_band() {
        let (w, h, packed_w, rgb, guard, alpha) = compute_packed_geometry(101, 161);
        assert_eq!((w, h), (100, 160));
        assert_eq!(packed_w, 100 * 2 + 8);
        assert_eq!(guard.x, 100);
        assert_eq!(guard.width, 8);
        assert_eq!(alpha.x, 108);
        assert_eq!(alpha.width, 100);
        assert_eq!(rgb.width, 100);

        let mut img = RgbaImage::new(100, 160);
        img.put_pixel(10, 20, Rgba([64, 128, 220, 192]));
        let packed = pack_single_rgba_frame_rgb24(&img, 100, 160);
        let stride = (packed_w as usize) * 3;
        let row = 20 * stride;

        // 左 RGB
        assert_eq!(&packed[row + 10 * 3..row + 10 * 3 + 3], &[64, 128, 220]);
        // 中间 8px 纯黑 Guard Band (x = 100..108)
        for gx in 100..108 {
            assert_eq!(&packed[row + gx * 3..row + gx * 3 + 3], &[0, 0, 0]);
        }
        // 右全分辨率 Alpha 灰度 (x = 108 + 10 = 118)
        assert_eq!(&packed[row + 118 * 3..row + 118 * 3 + 3], &[192, 192, 192]);
    }

    #[test]
    fn stage_push_copies_avloop_bundle_and_writes_active_pointer() {
        let sandbox = std::env::temp_dir().join(format!("avloop-stage-test-{}", Uuid::new_v4()));
        let src_bundle = sandbox.join("src").join("yanqing_idle.avloop");
        let target_stage = sandbox.join("agentsoul-stage");
        let studio_data = sandbox.join("studio-data");
        std::fs::create_dir_all(&src_bundle).unwrap();
        std::fs::write(src_bundle.join("stage_loop.json"), br#"{"schema":"agentsoul.avloop.v1"}"#)
            .unwrap();
        std::fs::write(src_bundle.join("loop.mp4"), b"fake-mp4-bytes").unwrap();
        std::fs::write(src_bundle.join("poster.png"), b"fake-png-bytes").unwrap();

        let receipt = push_avloop_to_agentsoul_stage(&src_bundle, Some(&target_stage), &studio_data)
            .expect("推送到舞台目录应成功");
        assert_eq!(receipt.copied_files.len(), 3);
        assert!(Path::new(&receipt.active_pointer_file).is_file());
        assert!(target_stage.join("yanqing_idle.avloop").join("loop.mp4").is_file());

        let _ = std::fs::remove_dir_all(&sandbox);
    }
}
