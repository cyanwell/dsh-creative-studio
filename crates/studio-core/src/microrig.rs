//! 工位 ①：二游级 12–18 层精品微动工坊 (`MicroMotion`) 核心算法与 `.microrig` 打包门禁。
//!
//! 设计目标：
//! 1. **保原画优先**：绝不用低分辨率 AI 局部重绘去篡改原画面庞与笔触；
//! 2. **反混合去污染 (Alpha Unmixing & Edge Decontamination)**：剥离半透明边缘混入的白底/纯色底雾气，
//!    杜绝在深黑底 `#080B12` 下暴露出刺眼白边；
//! 3. **双底验边与数学门禁**：量化 `#080B12` 深黑底边缘亮像素比 (`BrightFringeRatio`) 与
//!    14 层静态 Porter-Duff Over 重拼 `PSNR`（门禁阈值 `PSNR >= 38.0 dB`）；
//! 4. **标准 `.microrig` 导出**：产出含 `microrig.json`、`master_clean.png`、`preview_dark_080b12.png`、
//!    `preview_xuan_f4f1ea.png` 与 14 张带平滑余弦羽化的独立微动 PNG 图层目录及 `.microrig.zip` 包。

use chrono::Utc;
use image::{ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::zip_bundle::ZipWriter;

/// 静态重拼保真度硬门禁：`PSNR >= 38.0 dB`。
pub const MICRORIG_PSNR_GATE_DB: f64 = 38.0;
/// `#080B12` 深黑底边缘亮污染像素比建议门禁上限（`<= 3.5%`）。
pub const MICRORIG_MAX_BRIGHT_FRINGE_RATIO: f64 = 0.035;
/// 标准验边深黑底 `#080B12`。
pub const BACKDROP_OBSIDIAN_DARK_RGB: [u8; 3] = [0x08, 0x0B, 0x12];
/// 标准温润宣纸底 `#F4F1EA`。
pub const BACKDROP_XUAN_PAPER_RGB: [u8; 3] = [0xF4, 0xF1, 0xEA];
/// `.microrig` 清单协议版本。
pub const MICRORIG_SCHEMA: &str = "soulrig.microrig.v1";

#[derive(Debug, Error)]
pub enum MicroRigError {
    #[error("无法解码输入立绘图像: {0}")]
    DecodeImage(String),
    #[error("输入立绘尺寸非法 ({0}x{1})")]
    InvalidDimensions(u32, u32),
    #[error("输入立绘完全透明，未检测到有效角色像素")]
    EmptyForeground,
    #[error("编码 PNG 失败: {0}")]
    EncodePng(String),
    #[error("写入 .microrig 文件失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("打包 .microrig.zip 失败: {0}")]
    Zip(#[from] crate::zip_bundle::ZipError),
    #[error("序列化 microrig.json 失败: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MicroCropBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MicroLayerSpec {
    pub id: String,
    pub name: String,
    pub group: String,
    pub motion_role: String,
    pub z_index: i32,
    pub file: String,
    pub crop_box: MicroCropBox,
    pub pivot: [f32; 2],
    pub non_zero_pixels: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigQcReport {
    /// 14 层静态重拼相对于清洁原画的 PSNR（dB）。
    pub psnr_db: f64,
    /// 门禁要求最低 PSNR（38.0 dB）。
    pub psnr_gate_db: f64,
    /// 去污染后在 `#080B12` 深黑底下的边缘亮污染像素比 `[0.0, 1.0]`。
    pub bright_fringe_ratio: f64,
    /// 去污染前的原始边缘亮污染像素比 `[0.0, 1.0]`。
    pub raw_bright_fringe_ratio: f64,
    /// 检测到的轮廓边缘总像素数。
    pub edge_pixel_count: u64,
    /// 去污染后残留的亮边像素数。
    pub bright_edge_pixel_count: u64,
    /// 是否执行了纯色背景自动抠图反混合。
    pub auto_unmixed_solid_bg: bool,
    /// 采样估计的背景 RGB（若有）。
    pub estimated_bg_rgb: [u8; 3],
    pub dark_backdrop_hex: String,
    pub xuan_backdrop_hex: String,
    /// 综合质检是否通过（`psnr_db >= 38.0 && bright_fringe_ratio <= 0.08`）。
    pub passed_gate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigManifest {
    pub schema: String,
    pub name: String,
    pub created_at: String,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub layer_count: usize,
    pub master_file: String,
    pub recomposed_file: String,
    pub preview_dark_file: String,
    pub preview_xuan_file: String,
    pub qc: MicroRigQcReport,
    pub layers: Vec<MicroLayerSpec>,
}

#[derive(Debug, Clone)]
pub struct BuiltMicroLayer {
    pub spec: MicroLayerSpec,
    pub image: RgbaImage,
    pub png_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct BuiltMicroRig {
    pub manifest: MicroRigManifest,
    pub master_clean: RgbaImage,
    pub recomposed_static: RgbaImage,
    pub preview_dark: RgbaImage,
    pub preview_xuan: RgbaImage,
    pub layers: Vec<BuiltMicroLayer>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MicroRigExportReceipt {
    pub bundle_dir: String,
    pub zip_file: String,
    pub manifest_file: String,
    pub preview_dark_file: String,
    pub preview_xuan_file: String,
    pub layer_count: usize,
    pub qc: MicroRigQcReport,
}

#[derive(Debug, Clone, Copy)]
pub struct MicroRigBuildOptions {
    /// 是否开启边缘去污染反混合（默认 true）。
    pub decontaminate_edges: bool,
    /// 层间平滑余弦羽化半径（像素，默认 6px，确保呼吸微动不露缝）。
    pub feather_px: f32,
}

impl Default for MicroRigBuildOptions {
    fn default() -> Self {
        Self {
            decontaminate_edges: true,
            feather_px: 6.0,
        }
    }
}

/// 从字节流解码并构建 14 层二游级保原画精品微动包（内存态）。
pub fn build_microrig_from_bytes(
    name: &str,
    image_bytes: &[u8],
    options: MicroRigBuildOptions,
) -> Result<BuiltMicroRig, MicroRigError> {
    let decoded = image::load_from_memory(image_bytes)
        .map_err(|e| MicroRigError::DecodeImage(e.to_string()))?
        .to_rgba8();
    build_microrig_from_rgba(name, &decoded, options)
}

/// 从 `RgbaImage` 构建 14 层精品微动立绘并运行 `#080B12` 验边与静态重拼 `PSNR` 质检。
pub fn build_microrig_from_rgba(
    name: &str,
    src: &RgbaImage,
    options: MicroRigBuildOptions,
) -> Result<BuiltMicroRig, MicroRigError> {
    let (w, h) = src.dimensions();
    if w < 16 || h < 16 || w > 8192 || h > 8192 {
        return Err(MicroRigError::InvalidDimensions(w, h));
    }

    let (estimated_bg, solid_corners) = estimate_corner_background(src);
    let mut working = src.clone();
    let mut auto_unmixed_solid_bg = false;

    // 若四角几乎全不透明且颜色高度一致，说明输入是带纯色底（白底/宣纸底/绿幕）的原画，先执行软色距反混合抠图。
    if solid_corners {
        unmix_solid_background_in_place(&mut working, estimated_bg);
        auto_unmixed_solid_bg = true;
    }

    let (raw_fringe_ratio, _, _) = measure_dark_backdrop_bright_fringe(&working);

    let master_clean = if options.decontaminate_edges {
        decontaminate_alpha_fringe(&working, estimated_bg)
    } else {
        working
    };

    let bbox = foreground_bbox(&master_clean).ok_or(MicroRigError::EmptyForeground)?;
    let (bright_fringe_ratio, bright_edge_px, total_edge_px) =
        measure_dark_backdrop_bright_fringe(&master_clean);

    // 构建 14 个二游级标准微动图层（严格在 12–18 层区间内）
    let zones = build_14_layer_zones(bbox, w, h);
    let feather = options.feather_px.clamp(1.5, 24.0);
    let mut layer_images: Vec<RgbaImage> = (0..zones.len())
        .map(|_| RgbaImage::new(w, h))
        .collect();
    let mut non_zero_counts = vec![0u64; zones.len()];
    let mut weights = vec![0.0f64; zones.len()];

    for y in 0..h {
        for x in 0..w {
            let px = *master_clean.get_pixel(x, y);
            if px[3] == 0 {
                continue;
            }
            let a_target = f64::from(px[3]) / 255.0;
            let mut sum_w = 0.0f64;
            for (idx, zone) in zones.iter().enumerate() {
                let w_i = zone.weight_at(x as f32, y as f32, feather);
                weights[idx] = w_i;
                sum_w += w_i;
            }

            if sum_w <= 1e-8 {
                // 兜底归入躯干呼吸主层（index 3: 04_Torso_Breath），保证绝不漏掉任何原画像素
                weights.fill(0.0);
                weights[3] = 1.0;
                sum_w = 1.0;
            }

            // 归一化 Partition-of-Unity 权重
            let mut active_indices = Vec::new();
            for (idx, w_val) in weights.iter_mut().enumerate() {
                *w_val /= sum_w;
                if *w_val > 1e-5 {
                    active_indices.push(idx);
                }
            }

            if active_indices.len() == 1 {
                let idx = active_indices[0];
                layer_images[idx].put_pixel(x, y, px);
                non_zero_counts[idx] += 1;
            } else if px[3] == 255 {
                // 完全不透明像素：最底层激活层取 alpha=255 严密托底防微动露缝，上覆层按平滑权重羽化过渡
                let base_idx = active_indices[0];
                layer_images[base_idx].put_pixel(x, y, Rgba([px[0], px[1], px[2], 255]));
                non_zero_counts[base_idx] += 1;
                for &idx in &active_indices[1..] {
                    let a_u8 = (weights[idx] * 255.0).round().clamp(1.0, 255.0) as u8;
                    layer_images[idx].put_pixel(x, y, Rgba([px[0], px[1], px[2], a_u8]));
                    non_zero_counts[idx] += 1;
                }
            } else {
                // 半透明像素：精确求解 1 - A_target = \prod (1 - a_i)，即 a_i = 1 - (1 - A_target)^w_i
                let comp = (1.0 - a_target).max(1e-6);
                for &idx in &active_indices {
                    let a_i = 1.0 - comp.powf(weights[idx]);
                    let a_u8 = (a_i * 255.0).round().clamp(0.0, 255.0) as u8;
                    if a_u8 > 0 {
                        layer_images[idx].put_pixel(x, y, Rgba([px[0], px[1], px[2], a_u8]));
                        non_zero_counts[idx] += 1;
                    }
                }
            }
        }
    }

    // 静态 Porter-Duff Over 重拼验证（从底到顶 z_index 顺序）
    let recomposed_static = recompose_layers_over(&layer_images, w, h);
    let psnr_db = compute_composite_psnr_db(
        &master_clean,
        &recomposed_static,
        BACKDROP_OBSIDIAN_DARK_RGB,
    );

    let preview_dark = composite_on_solid_rgb(&recomposed_static, BACKDROP_OBSIDIAN_DARK_RGB);
    let preview_xuan = composite_on_solid_rgb(&recomposed_static, BACKDROP_XUAN_PAPER_RGB);

    let passed_gate = psnr_db >= MICRORIG_PSNR_GATE_DB && bright_fringe_ratio <= 0.08;
    let qc = MicroRigQcReport {
        psnr_db: round2(psnr_db),
        psnr_gate_db: MICRORIG_PSNR_GATE_DB,
        bright_fringe_ratio: round4(bright_fringe_ratio),
        raw_bright_fringe_ratio: round4(raw_fringe_ratio),
        edge_pixel_count: total_edge_px,
        bright_edge_pixel_count: bright_edge_px,
        auto_unmixed_solid_bg,
        estimated_bg_rgb: estimated_bg,
        dark_backdrop_hex: "#080B12".to_owned(),
        xuan_backdrop_hex: "#F4F1EA".to_owned(),
        passed_gate,
    };

    let mut built_layers = Vec::with_capacity(zones.len());
    let mut specs = Vec::with_capacity(zones.len());
    for (idx, (zone, img)) in zones.into_iter().zip(layer_images.into_iter()).enumerate() {
        let crop = foreground_bbox(&img).unwrap_or(MicroCropBox {
            x: zone.pivot_px(w, h).0.min(w - 1),
            y: zone.pivot_px(w, h).1.min(h - 1),
            width: 1,
            height: 1,
        });
        let file_rel = format!("layers/{}.png", zone.id);
        let png_bytes = encode_png(&img)?;
        let spec = MicroLayerSpec {
            id: zone.id.to_owned(),
            name: zone.name.to_owned(),
            group: zone.group.to_owned(),
            motion_role: zone.motion_role.to_owned(),
            z_index: (idx as i32) * 10,
            file: file_rel,
            crop_box: crop,
            pivot: zone.pivot_norm,
            non_zero_pixels: non_zero_counts[idx],
        };
        specs.push(spec.clone());
        built_layers.push(BuiltMicroLayer {
            spec,
            image: img,
            png_bytes,
        });
    }

    let clean_name = if name.trim().is_empty() {
        "portrait_microrig"
    } else {
        name.trim()
    };

    let manifest = MicroRigManifest {
        schema: MICRORIG_SCHEMA.to_owned(),
        name: clean_name.to_owned(),
        created_at: Utc::now().to_rfc3339(),
        canvas_width: w,
        canvas_height: h,
        layer_count: specs.len(),
        master_file: "master_clean.png".to_owned(),
        recomposed_file: "recomposed_static.png".to_owned(),
        preview_dark_file: "preview_dark_080b12.png".to_owned(),
        preview_xuan_file: "preview_xuan_f4f1ea.png".to_owned(),
        qc,
        layers: specs,
    };

    Ok(BuiltMicroRig {
        manifest,
        master_clean,
        recomposed_static,
        preview_dark,
        preview_xuan,
        layers: built_layers,
    })
}

/// 将构建好的 `BuiltMicroRig` 导出为标准 `<slug>.microrig/` 目录与 `<slug>.microrig.zip` 单文件归档。
pub fn export_microrig_bundle(
    built: &BuiltMicroRig,
    parent_output_dir: &Path,
    slug: &str,
) -> Result<MicroRigExportReceipt, MicroRigError> {
    let safe_slug = sanitize_slug(slug);
    let bundle_dir = parent_output_dir.join(format!("{safe_slug}.microrig"));
    let layers_dir = bundle_dir.join("layers");
    std::fs::create_dir_all(&layers_dir)?;

    let master_bytes = encode_png(&built.master_clean)?;
    let recomposed_bytes = encode_png(&built.recomposed_static)?;
    let dark_bytes = encode_png(&built.preview_dark)?;
    let xuan_bytes = encode_png(&built.preview_xuan)?;
    let manifest_bytes = serde_json::to_vec_pretty(&built.manifest)?;

    let manifest_path = bundle_dir.join("microrig.json");
    let dark_path = bundle_dir.join("preview_dark_080b12.png");
    let xuan_path = bundle_dir.join("preview_xuan_f4f1ea.png");
    std::fs::write(&manifest_path, &manifest_bytes)?;
    std::fs::write(bundle_dir.join("master_clean.png"), &master_bytes)?;
    std::fs::write(bundle_dir.join("recomposed_static.png"), &recomposed_bytes)?;
    std::fs::write(&dark_path, &dark_bytes)?;
    std::fs::write(&xuan_path, &xuan_bytes)?;

    let mut zip_buf = Vec::new();
    let mut zip = ZipWriter::new(&mut zip_buf);
    zip.add("microrig.json", &manifest_bytes)?;
    zip.add("master_clean.png", &master_bytes)?;
    zip.add("recomposed_static.png", &recomposed_bytes)?;
    zip.add("preview_dark_080b12.png", &dark_bytes)?;
    zip.add("preview_xuan_f4f1ea.png", &xuan_bytes)?;

    for layer in &built.layers {
        let disk_path = bundle_dir.join(&layer.spec.file);
        if let Some(parent) = disk_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&disk_path, &layer.png_bytes)?;
        zip.add(&layer.spec.file, &layer.png_bytes)?;
    }
    zip.finish()?;

    let zip_path: PathBuf = parent_output_dir.join(format!("{safe_slug}.microrig.zip"));
    std::fs::write(&zip_path, zip_buf)?;

    Ok(MicroRigExportReceipt {
        bundle_dir: crate::strip_verbatim_prefix(&bundle_dir.to_string_lossy()),
        zip_file: crate::strip_verbatim_prefix(&zip_path.to_string_lossy()),
        manifest_file: crate::strip_verbatim_prefix(&manifest_path.to_string_lossy()),
        preview_dark_file: crate::strip_verbatim_prefix(&dark_path.to_string_lossy()),
        preview_xuan_file: crate::strip_verbatim_prefix(&xuan_path.to_string_lossy()),
        layer_count: built.layers.len(),
        qc: built.manifest.qc.clone(),
    })
}

/// 量化图像在深黑底 `#080B12` 下的轮廓边缘亮边像素比 `BrightFringeRatio`。
///
/// 返回 `(ratio, bright_edge_pixels, total_edge_pixels)`。
pub fn measure_dark_backdrop_bright_fringe(img: &RgbaImage) -> (f64, u64, u64) {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return (0.0, 0, 0);
    }
    let mut total_edge = 0u64;
    let mut bright_edge = 0u64;

    for y in 0..h {
        for x in 0..w {
            let p = *img.get_pixel(x, y);
            let a = p[3];
            if a < 8 || a > 246 {
                continue;
            }
            // 判断是否处在角色轮廓外缘带（邻域含透明像素 a < 24）
            let mut touches_outside = false;
            let y0 = y.saturating_sub(2);
            let y1 = (y + 2).min(h - 1);
            let x0 = x.saturating_sub(2);
            let x1 = (x + 2).min(w - 1);
            'nbr: for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if img.get_pixel(nx, ny)[3] < 24 {
                        touches_outside = true;
                        break 'nbr;
                    }
                }
            }
            if !touches_outside {
                continue;
            }

            total_edge += 1;
            let luma = rgb_luma([p[0], p[1], p[2]]);
            let sat = rgb_saturation([p[0], p[1], p[2]]);

            // 搜索向内 6px 内最近的不透明主体参考色（alpha >= 248）
            if let Some(inner_rgb) = nearest_opaque_neighbor_rgb(img, x, y, 6) {
                let inner_luma = rgb_luma(inner_rgb);
                // 半透明像素 RGB 比紧邻内部主体显著发白发亮，即为白底残留光晕污染
                if (luma > inner_luma + 26.0 && luma > 180.0)
                    || (luma > 215.0 && sat < 0.16 && inner_luma < 185.0)
                {
                    bright_edge += 1;
                }
            } else if luma > 220.0 && sat < 0.14 {
                bright_edge += 1;
            }
        }
    }

    if total_edge == 0 {
        (0.0, 0, 0)
    } else {
        (bright_edge as f64 / total_edge as f64, bright_edge, total_edge)
    }
}

/// 反混合去污染：剥离半透明边缘混入的白底/背景色雾气，并将边缘色向邻近纯前景收敛。
pub fn decontaminate_alpha_fringe(src: &RgbaImage, bg_hint: [u8; 3]) -> RgbaImage {
    let (w, h) = src.dimensions();
    let mut out = src.clone();
    let bg_f = [
        f32::from(bg_hint[0]),
        f32::from(bg_hint[1]),
        f32::from(bg_hint[2]),
    ];

    for y in 0..h {
        for x in 0..w {
            let p = *src.get_pixel(x, y);
            let a = p[3];
            if a == 0 {
                out.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                continue;
            }
            if a >= 250 {
                continue;
            }

            let alpha = (f32::from(a) / 255.0).clamp(0.04, 0.99);
            // 1) 逆向解混 C_fg = (C_obs - (1 - alpha) * Bg) / alpha
            let unmixed = [
                ((f32::from(p[0]) - (1.0 - alpha) * bg_f[0]) / alpha).clamp(0.0, 255.0),
                ((f32::from(p[1]) - (1.0 - alpha) * bg_f[1]) / alpha).clamp(0.0, 255.0),
                ((f32::from(p[2]) - (1.0 - alpha) * bg_f[2]) / alpha).clamp(0.0, 255.0),
            ];

            // 2) 若周边存在不透明真实主体像素，将极薄半透明边缘向主体真实颜色做色彩延展（Color Bleed），彻底断绝白雾
            let final_rgb = if let Some(inner) = nearest_opaque_neighbor_rgb(src, x, y, 6) {
                let inner_f = [
                    f32::from(inner[0]),
                    f32::from(inner[1]),
                    f32::from(inner[2]),
                ];
                let src_luma = rgb_luma([p[0], p[1], p[2]]);
                let inner_luma = rgb_luma(inner);
                let contaminated = src_luma > inner_luma + 14.0 || alpha < 0.65;
                let bleed_t = if contaminated {
                    (1.0 - alpha * 0.75).clamp(0.35, 0.95)
                } else {
                    (1.0 - alpha).clamp(0.0, 0.45)
                };
                [
                    (unmixed[0] * (1.0 - bleed_t) + inner_f[0] * bleed_t)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                    (unmixed[1] * (1.0 - bleed_t) + inner_f[1] * bleed_t)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                    (unmixed[2] * (1.0 - bleed_t) + inner_f[2] * bleed_t)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                ]
            } else {
                [
                    unmixed[0].round() as u8,
                    unmixed[1].round() as u8,
                    unmixed[2].round() as u8,
                ]
            };

            out.put_pixel(x, y, Rgba([final_rgb[0], final_rgb[1], final_rgb[2], a]));
        }
    }
    out
}

/// 计算两幅 RGBA 图像在指定验边底色合成后的峰值信噪比 `PSNR (dB)`。
pub fn compute_composite_psnr_db(
    reference: &RgbaImage,
    candidate: &RgbaImage,
    backdrop_rgb: [u8; 3],
) -> f64 {
    let (w, h) = reference.dimensions();
    if candidate.dimensions() != (w, h) || w == 0 || h == 0 {
        return 0.0;
    }
    let bg = [
        f64::from(backdrop_rgb[0]),
        f64::from(backdrop_rgb[1]),
        f64::from(backdrop_rgb[2]),
    ];
    let mut sum_sq = 0.0f64;
    let total_channels = (w as u64) * (h as u64) * 3;

    for (p_ref, p_cand) in reference.pixels().zip(candidate.pixels()) {
        let a_r = f64::from(p_ref[3]) / 255.0;
        let a_c = f64::from(p_cand[3]) / 255.0;
        for ch in 0..3 {
            let c_r = f64::from(p_ref[ch]) * a_r + bg[ch] * (1.0 - a_r);
            let c_c = f64::from(p_cand[ch]) * a_c + bg[ch] * (1.0 - a_c);
            let diff = c_r - c_c;
            sum_sq += diff * diff;
        }
    }

    let mse = sum_sq / (total_channels as f64);
    if mse <= 1e-7 {
        99.0
    } else {
        (10.0 * ((255.0f64 * 255.0f64) / mse).log10()).min(99.0)
    }
}

/// 将多层 RGBA 按顺序执行标准 Porter-Duff Over 静态重拼。
pub fn recompose_layers_over(layers: &[RgbaImage], width: u32, height: u32) -> RgbaImage {
    let mut acc_premult = vec![[0.0f64; 4]; (width as usize) * (height as usize)];
    let stride = width as usize;

    for layer in layers {
        for y in 0..height {
            let row = (y as usize) * stride;
            for x in 0..width {
                let p = *layer.get_pixel(x, y);
                if p[3] == 0 {
                    continue;
                }
                let src_a = f64::from(p[3]) / 255.0;
                let dst = &mut acc_premult[row + (x as usize)];
                let inv_src_a = 1.0 - src_a;
                dst[0] = (f64::from(p[0]) / 255.0) * src_a + dst[0] * inv_src_a;
                dst[1] = (f64::from(p[1]) / 255.0) * src_a + dst[1] * inv_src_a;
                dst[2] = (f64::from(p[2]) / 255.0) * src_a + dst[2] * inv_src_a;
                dst[3] = src_a + dst[3] * inv_src_a;
            }
        }
    }

    let mut out = RgbaImage::new(width, height);
    for y in 0..height {
        let row = (y as usize) * stride;
        for x in 0..width {
            let d = acc_premult[row + (x as usize)];
            if d[3] <= 1e-6 {
                out.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            } else {
                let a = d[3].clamp(0.0, 1.0);
                let r = ((d[0] / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                let g = ((d[1] / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                let b = ((d[2] / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                let a_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                out.put_pixel(x, y, Rgba([r, g, b, a_u8]));
            }
        }
    }
    out
}

/// 将透明 RGBA 立绘合成到指定纯色验边底板上。
pub fn composite_on_solid_rgb(src: &RgbaImage, bg: [u8; 3]) -> RgbaImage {
    let (w, h) = src.dimensions();
    let mut out = RgbaImage::new(w, h);
    let bg_f = [f32::from(bg[0]), f32::from(bg[1]), f32::from(bg[2])];
    for y in 0..h {
        for x in 0..w {
            let p = *src.get_pixel(x, y);
            let a = f32::from(p[3]) / 255.0;
            let r = (f32::from(p[0]) * a + bg_f[0] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            let g = (f32::from(p[1]) * a + bg_f[1] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            let b = (f32::from(p[2]) * a + bg_f[2] * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    out
}

fn estimate_corner_background(img: &RgbaImage) -> ([u8; 3], bool) {
    let (w, h) = img.dimensions();
    let pad_x = (w / 24).clamp(1, 16);
    let pad_y = (h / 24).clamp(1, 16);
    let corners = [
        (0, 0, pad_x, pad_y),
        (w - pad_x, 0, w, pad_y),
        (0, h - pad_y, pad_x, h),
        (w - pad_x, h - pad_y, w, h),
    ];

    let mut samples: Vec<[u8; 4]> = Vec::new();
    for (x0, y0, x1, y1) in corners {
        for y in y0..y1 {
            for x in x0..x1 {
                samples.push(img.get_pixel(x, y).0);
            }
        }
    }
    if samples.is_empty() {
        return ([255, 255, 255], false);
    }

    let opaque_count = samples.iter().filter(|p| p[3] >= 248).count();
    let mostly_opaque = opaque_count * 10 >= samples.len() * 9;
    if !mostly_opaque {
        // 已经是透明底，默认常见混边污染源为白底 [255, 255, 255]
        return ([255, 255, 255], false);
    }

    let mut rs: Vec<u8> = samples.iter().map(|p| p[0]).collect();
    let mut gs: Vec<u8> = samples.iter().map(|p| p[1]).collect();
    let mut bs: Vec<u8> = samples.iter().map(|p| p[2]).collect();
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = samples.len() / 2;
    let med = [rs[mid], gs[mid], bs[mid]];

    // 验证四角方差确实很小（纯色底而非满幅插画背景）
    let mean_dist: f32 = samples
        .iter()
        .map(|p| color_dist([p[0], p[1], p[2]], med))
        .sum::<f32>()
        / (samples.len() as f32);

    (med, mean_dist <= 18.0)
}

fn unmix_solid_background_in_place(img: &mut RgbaImage, bg: [u8; 3]) {
    let low_thresh = 14.0f32;
    let high_thresh = 68.0f32;
    let bg_f = [f32::from(bg[0]), f32::from(bg[1]), f32::from(bg[2])];

    for p in img.pixels_mut() {
        let dist = color_dist([p[0], p[1], p[2]], bg);
        if dist <= low_thresh {
            *p = Rgba([0, 0, 0, 0]);
        } else if dist < high_thresh {
            let t = ((dist - low_thresh) / (high_thresh - low_thresh)).clamp(0.02, 1.0);
            let smooth_a = t * t * (3.0 - 2.0 * t);
            let r = ((f32::from(p[0]) - (1.0 - smooth_a) * bg_f[0]) / smooth_a.max(0.08))
                .round()
                .clamp(0.0, 255.0) as u8;
            let g = ((f32::from(p[1]) - (1.0 - smooth_a) * bg_f[1]) / smooth_a.max(0.08))
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = ((f32::from(p[2]) - (1.0 - smooth_a) * bg_f[2]) / smooth_a.max(0.08))
                .round()
                .clamp(0.0, 255.0) as u8;
            let a_u8 = (smooth_a * (f32::from(p[3]) / 255.0) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            *p = Rgba([r, g, b, a_u8]);
        }
    }
}

fn nearest_opaque_neighbor_rgb(img: &RgbaImage, cx: u32, cy: u32, radius: u32) -> Option<[u8; 3]> {
    let (w, h) = img.dimensions();
    let mut best_d2 = u32::MAX;
    let mut best_rgb = None;
    let x0 = cx.saturating_sub(radius);
    let x1 = (cx + radius).min(w - 1);
    let y0 = cy.saturating_sub(radius);
    let y1 = (cy + radius).min(h - 1);

    for ny in y0..=y1 {
        for nx in x0..=x1 {
            let p = *img.get_pixel(nx, ny);
            if p[3] >= 248 {
                let dx = cx.abs_diff(nx);
                let dy = cy.abs_diff(ny);
                let d2 = dx * dx + dy * dy;
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_rgb = Some([p[0], p[1], p[2]]);
                }
            }
        }
    }
    best_rgb
}

fn foreground_bbox(img: &RgbaImage) -> Option<MicroCropBox> {
    let (w, h) = img.dimensions();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;

    for y in 0..h {
        for x in 0..w {
            if img.get_pixel(x, y)[3] > 0 {
                any = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    any.then(|| MicroCropBox {
        x: min_x,
        y: min_y,
        width: max_x - min_x + 1,
        height: max_y - min_y + 1,
    })
}

struct LayerZone {
    id: &'static str,
    name: &'static str,
    group: &'static str,
    motion_role: &'static str,
    rect: [f32; 4], // [x0, y0, x1, y1] in pixel coords
    pivot_norm: [f32; 2],
}

impl LayerZone {
    fn weight_at(&self, x: f32, y: f32, feather: f32) -> f64 {
        let [x0, y0, x1, y1] = self.rect;
        let dx = if x < x0 {
            x0 - x
        } else if x > x1 {
            x - x1
        } else {
            0.0
        };
        let dy = if y < y0 {
            y0 - y
        } else if y > y1 {
            y - y1
        } else {
            0.0
        };
        let dist = (dx * dx + dy * dy).sqrt();
        if dist <= 0.0 {
            1.0
        } else if dist >= feather {
            0.0
        } else {
            let t = (dist / feather) as f64;
            0.5 * (1.0 + (std::f64::consts::PI * t).cos())
        }
    }

    fn pivot_px(&self, w: u32, h: u32) -> (u32, u32) {
        (
            (self.pivot_norm[0] * (w as f32)).round().clamp(0.0, (w - 1) as f32) as u32,
            (self.pivot_norm[1] * (h as f32)).round().clamp(0.0, (h - 1) as f32) as u32,
        )
    }
}

fn build_14_layer_zones(bbox: MicroCropBox, canvas_w: u32, canvas_h: u32) -> Vec<LayerZone> {
    let bx0 = bbox.x as f32;
    let by0 = bbox.y as f32;
    let bw = (bbox.width as f32).max(16.0);
    let bh = (bbox.height as f32).max(16.0);
    let bx1 = bx0 + bw;
    let by1 = by0 + bh;
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;

    let norm = |px: f32, py: f32| -> [f32; 2] {
        [(px / cw).clamp(0.0, 1.0), (py / ch).clamp(0.0, 1.0)]
    };

    vec![
        LayerZone {
            id: "01_BackAura_Hem",
            name: "后摆与背光下缘",
            group: "Backdrop",
            motion_role: "sway_slow",
            rect: [bx0, by0 + bh * 0.76, bx1, by1],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.76),
        },
        LayerZone {
            id: "02_Hair_Back",
            name: "后发垂落主层",
            group: "HairBack",
            motion_role: "pendulum_hair_back",
            rect: [bx0, by0 + bh * 0.18, bx0 + bw * 0.24, by0 + bh * 0.78],
            pivot_norm: norm(bx0 + bw * 0.35, by0 + bh * 0.18),
        },
        LayerZone {
            id: "03_Body_Lower",
            name: "下装与衣摆层",
            group: "Body",
            motion_role: "cloth_sway",
            rect: [bx0 + bw * 0.18, by0 + bh * 0.56, bx0 + bw * 0.82, by0 + bh * 0.80],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.56),
        },
        LayerZone {
            id: "04_Torso_Breath",
            name: "胸腹呼吸主干层",
            group: "Body",
            motion_role: "breath_core",
            rect: [bx0 + bw * 0.24, by0 + bh * 0.33, bx0 + bw * 0.76, by0 + bh * 0.58],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.52),
        },
        LayerZone {
            id: "05_Arm_L_Sleeve",
            name: "左袖与左臂微动层",
            group: "Arms",
            motion_role: "arm_sway_left",
            rect: [bx0, by0 + bh * 0.33, bx0 + bw * 0.28, by0 + bh * 0.68],
            pivot_norm: norm(bx0 + bw * 0.26, by0 + bh * 0.35),
        },
        LayerZone {
            id: "06_Arm_R_Sleeve",
            name: "右袖与右臂微动层",
            group: "Arms",
            motion_role: "arm_sway_right",
            rect: [bx0 + bw * 0.72, by0 + bh * 0.33, bx1, by0 + bh * 0.78],
            pivot_norm: norm(bx0 + bw * 0.74, by0 + bh * 0.35),
        },
        LayerZone {
            id: "07_Neck_Collar",
            name: "颈部与领口衔接层",
            group: "Body",
            motion_role: "neck_follow",
            rect: [bx0 + bw * 0.36, by0 + bh * 0.26, bx0 + bw * 0.64, by0 + bh * 0.35],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.33),
        },
        LayerZone {
            id: "08_Head_Base",
            name: "面庞原画核心保真层",
            group: "Head",
            motion_role: "head_pose_preserve",
            rect: [bx0 + bw * 0.30, by0 + bh * 0.11, bx0 + bw * 0.70, by0 + bh * 0.28],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.27),
        },
        LayerZone {
            id: "09_Eye_L_Highlight",
            name: "左眼眸高光微动层",
            group: "Face",
            motion_role: "eye_shimmer_left",
            rect: [bx0 + bw * 0.34, by0 + bh * 0.15, bx0 + bw * 0.48, by0 + bh * 0.21],
            pivot_norm: norm(bx0 + bw * 0.41, by0 + bh * 0.18),
        },
        LayerZone {
            id: "10_Eye_R_Highlight",
            name: "右眼眸高光微动层",
            group: "Face",
            motion_role: "eye_shimmer_right",
            rect: [bx0 + bw * 0.52, by0 + bh * 0.15, bx0 + bw * 0.66, by0 + bh * 0.21],
            pivot_norm: norm(bx0 + bw * 0.59, by0 + bh * 0.18),
        },
        LayerZone {
            id: "11_Brow_Expression",
            name: "眉弓微表情层",
            group: "Face",
            motion_role: "brow_subtle",
            rect: [bx0 + bw * 0.33, by0 + bh * 0.12, bx0 + bw * 0.67, by0 + bh * 0.155],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.14),
        },
        LayerZone {
            id: "12_Hair_Side_L",
            name: "左侧鬓发丝摆动层",
            group: "HairFront",
            motion_role: "pendulum_hair_side_l",
            rect: [bx0 + bw * 0.14, by0 + bh * 0.08, bx0 + bw * 0.33, by0 + bh * 0.34],
            pivot_norm: norm(bx0 + bw * 0.28, by0 + bh * 0.10),
        },
        LayerZone {
            id: "13_Hair_Side_R",
            name: "右侧鬓发丝摆动层",
            group: "HairFront",
            motion_role: "pendulum_hair_side_r",
            rect: [bx0 + bw * 0.67, by0 + bh * 0.08, bx1, by0 + bh * 0.34],
            pivot_norm: norm(bx0 + bw * 0.72, by0 + bh * 0.10),
        },
        LayerZone {
            id: "14_Hair_Front_Accessory",
            name: "前刘海与发饰顶层",
            group: "HairFront",
            motion_role: "pendulum_bangs",
            rect: [bx0, by0, bx1, by0 + bh * 0.125],
            pivot_norm: norm(bx0 + bw * 0.50, by0 + bh * 0.04),
        },
    ]
}

fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, MicroRigError> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .map_err(|e| MicroRigError::EncodePng(e.to_string()))?;
    Ok(buf)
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
        "portrait_microrig".to_owned()
    } else {
        out
    }
}

fn rgb_luma(rgb: [u8; 3]) -> f32 {
    0.299 * f32::from(rgb[0]) + 0.587 * f32::from(rgb[1]) + 0.114 * f32::from(rgb[2])
}

fn rgb_saturation(rgb: [u8; 3]) -> f32 {
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    if max_c <= 1e-5 {
        0.0
    } else {
        (max_c - min_c) / max_c
    }
}

fn color_dist(a: [u8; 3], b: [u8; 3]) -> f32 {
    let dr = f32::from(a[0]) - f32::from(b[0]);
    let dg = f32::from(a[1]) - f32::from(b[1]);
    let db = f32::from(a[2]) - f32::from(b[2]);
    (dr * dr + dg * dg + db * db).sqrt()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn synthetic_white_fringed_portrait() -> RgbaImage {
        let (w, h) = (160u32, 220u32);
        let mut img = RgbaImage::new(w, h);
        let cx = 80.0f32;
        let cy = 110.0f32;
        let rx = 46.0f32;
        let ry = 82.0f32;

        for y in 0..h {
            for x in 0..w {
                let nx = (x as f32 - cx) / rx;
                let ny = (y as f32 - cy) / ry;
                let r = (nx * nx + ny * ny).sqrt();
                if r <= 0.92 {
                    // 深玄青墨发与服饰主体
                    let base_r = (32 + (y % 24)) as u8;
                    let base_g = (48 + (x % 28)) as u8;
                    let base_b = 76u8;
                    img.put_pixel(x, y, Rgba([base_r, base_g, base_b, 255]));
                } else if r <= 1.04 {
                    // 模拟典型白底抠图残留：半透明边缘混入了刺眼纯白 [248, 250, 252]
                    let t = ((1.04 - r) / 0.12).clamp(0.08, 0.92);
                    let a = (t * 255.0).round() as u8;
                    img.put_pixel(x, y, Rgba([248, 250, 252, a]));
                } else {
                    img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                }
            }
        }
        img
    }

    #[test]
    fn microrig_decontaminates_white_fringe_and_passes_38db_psnr_gate() {
        let dirty = synthetic_white_fringed_portrait();
        let (before_ratio, before_bright, total_edge) = measure_dark_backdrop_bright_fringe(&dirty);
        assert!(total_edge > 50, "应当检测到有效边缘带");
        assert!(
            before_ratio > 0.50 && before_bright > 30,
            "未去污染前在 #080B12 深黑底下应检出明显亮白边: ratio={before_ratio}"
        );

        let built = build_microrig_from_rgba("砚青_精品微动测试", &dirty, MicroRigBuildOptions::default())
            .expect("microrig 构建应成功");

        assert!(
            (12..=18).contains(&built.manifest.layer_count),
            "精品微动工坊层数必须在 12..=18 黄金区间，实际={}",
            built.manifest.layer_count
        );
        assert_eq!(built.manifest.layer_count, 14);
        assert!(
            built.manifest.qc.bright_fringe_ratio < before_ratio * 0.15,
            "反混合去污染后 #080B12 亮边像素比应大幅下降: before={before_ratio}, after={}",
            built.manifest.qc.bright_fringe_ratio
        );
        assert!(
            built.manifest.qc.psnr_db >= MICRORIG_PSNR_GATE_DB,
            "14 层静态重拼 PSNR 必须 >= 38.0 dB 门禁，实际={} dB",
            built.manifest.qc.psnr_db
        );
        assert!(built.manifest.qc.passed_gate);

        let out_dir = std::env::temp_dir().join(format!("microrig-test-{}", Uuid::new_v4()));
        let receipt = export_microrig_bundle(&built, &out_dir, "yanqing_test")
            .expect("导出 .microrig 目录与 zip 应成功");
        assert!(Path::new(&receipt.manifest_file).is_file());
        assert!(Path::new(&receipt.preview_dark_file).is_file());
        assert!(Path::new(&receipt.preview_xuan_file).is_file());
        assert!(Path::new(&receipt.zip_file).is_file());

        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
